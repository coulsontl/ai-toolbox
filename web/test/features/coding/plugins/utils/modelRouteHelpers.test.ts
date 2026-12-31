/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';
import type { TFunction } from 'i18next';
import type {
  ModelRouteCondition,
  ModelRouteTargetWhen,
  PluginProviderModel,
} from '../../../../../services/pluginsApi.ts';

import {
  buildGlobalPricingUpsert,
  buildModelRouteProviderModelIds,
  buildModelRouteTableGridLayout,
  collectModelRouteModelTypeOptions,
  collectModelRoutePresets,
  collectModelRouteProviderOptions,
  collectModelRouteTagOptions,
  collectPresetModelsForDeveloper,
  collectPresetReasoningEfforts,
  computePriorityWeightPreview,
  convertModelRouteTargetWhenDraftToSingleGroup,
  countAvailableRouteChannels,
  countModelRouteConditions,
  countRouteChannelAvailability,
  createEmptyModelRouteTargetWhenDraft,
  decideGlobalPricingMutation,
  DEFAULT_MODEL_ROUTE_CARD,
  DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY,
  deriveModelRouterEndpoints,
  draftFromTargetWhen,
  EMPTY_MODEL_ROUTE_PRICING_DRAFT,
  filterModelRoutePreviewGroups,
  filterModelRoutes,
  findModelRoutePresetById,
  flattenModelRouteConditions,
  formatModelRouteConditionSummary,
  formatModelRouterRetrySummary,
  formatPricingDecimal,
  getAllowedOperatorsForConditionField,
  getDefaultConditionItemForField,
  getModelRouteConditionFieldKey,
  getNextModelRouteTargetDefaults,
  groupModelRoutesByFamily,
  inferImportedModelDeveloper,
  inferModelFamily,
  inferPluginProtocolLabel,
  inferPresetModelType,
  isNestedModelRouteCondition,
  isPricingDraftEmpty,
  MODEL_DEVELOPER_BRAND,
  MODEL_ROUTE_CONDITION_FIELD_KEYS,
  MODEL_ROUTE_DAILY_TIME_PATTERN,
  MODEL_ROUTE_DEVELOPER_ORDER,
  MODEL_ROUTE_HEADER_SUGGESTIONS,
  MODEL_ROUTE_MODEL_TYPES,
  MODEL_ROUTE_OPTIONAL_COLUMNS,
  MODEL_ROUTE_REASONING_EFFORTS,
  MODEL_ROUTE_REQUEST_FORMATS,
  MODEL_ROUTE_TABLE_COLUMN_SPECS,
  modelRouteDeveloperLabel,
  modelRouteModelTypeLabel,
  normalizeModelRouteCard,
  normalizeModelRouteColumnVisibility,
  normalizeModelRouteModelType,
  normalizePricingDraftValue,
  presetModelToRouteFields,
  pricingDraftFromResolved,
  pricingDraftsEqual,
  resolveModelRouteDeveloper,
  resolveModelRouteTargetChannelStatus,
  resolveModelRouteTargetModelIdFromInput,
  resolveModelRouteTargetModelInputValue,
  resolveModelRouteTargetStatus,
  sortModelRouteTargets,
  targetWhenFromDraft,
  validateModelRouteTargetWhen,
  type ModelRouteChannelAvailability,
  type ModelRouteResizableColumnKey,
} from '../../../../../features/coding/plugins/utils/modelRouteHelpers.ts';
import type {
  ColumnWidthsMap,
} from '../../../../../components/common/TableColumnResize/columnWidths.ts';
import {
  NON_CHAT_PRESET_MODELS,
  resetNonChatPresetModelsToDefaults,
  updateNonChatPresetModels,
} from '../../../../../features/coding/plugins/utils/nonChatPresetModels.ts';

test('inferModelFamily classifies mainstream model IDs by vendor', () => {
  assert.equal(inferModelFamily('claude-sonnet-4-6'), 'anthropic');
  assert.equal(inferModelFamily('anthropic/claude-opus-4-6'), 'anthropic');
  assert.equal(inferModelFamily('gpt-5.1'), 'openai');
  assert.equal(inferModelFamily('chatgpt-4o-latest'), 'openai');
  assert.equal(inferModelFamily('o3-mini'), 'openai');
  assert.equal(inferModelFamily('o4-mini-high'), 'openai');
  assert.equal(inferModelFamily('codex-mini-latest'), 'openai');
  assert.equal(inferModelFamily('gemini-2.5-pro'), 'google');
  assert.equal(inferModelFamily('qwen3-coder-plus'), 'qwen');
  assert.equal(inferModelFamily('qwq-32b'), 'qwen');
  assert.equal(inferModelFamily('deepseek-chat'), 'deepseek');
  assert.equal(inferModelFamily('glm-4.6'), 'zhipu');
  assert.equal(inferModelFamily('kimi-k2-thinking'), 'kimi');
  assert.equal(inferModelFamily('moonshot-v1-128k'), 'kimi');
  assert.equal(inferModelFamily('grok-4-fast'), 'xai');
  assert.equal(inferModelFamily('minimax-m2'), 'minimax');
  assert.equal(inferModelFamily('llama-3.3-70b'), 'meta');
  assert.equal(inferModelFamily('meta-llama-4'), 'meta');
  assert.equal(inferModelFamily('mistral-large-latest'), 'mistral');
  assert.equal(inferModelFamily('mixtral-8x22b'), 'mistral');
  assert.equal(inferModelFamily('step-3.7-flash'), 'step');
  assert.equal(inferModelFamily('stepfun-3'), 'step');
  assert.equal(inferModelFamily('agnes-3.0-flash'), 'other');
  assert.equal(inferModelFamily(''), 'other');
});

test('inferModelFamily recognizes non-chat model and vendor prefixes', () => {
  // OpenAI non-chat families.
  assert.equal(inferModelFamily('text-embedding-3-large'), 'openai');
  assert.equal(inferModelFamily('text-embedding-3-small'), 'openai');
  assert.equal(inferModelFamily('text-embedding-ada-002'), 'openai');
  assert.equal(inferModelFamily('whisper-1'), 'openai');
  assert.equal(inferModelFamily('tts-1'), 'openai');
  assert.equal(inferModelFamily('tts-1-hd'), 'openai');
  assert.equal(inferModelFamily('dall-e-3'), 'openai');
  assert.equal(inferModelFamily('sora-2'), 'openai');
  assert.equal(inferModelFamily('gpt-image-2'), 'openai');
  assert.equal(inferModelFamily('chatgpt-image-latest'), 'openai');
  assert.equal(inferModelFamily('gpt-realtime-2.1'), 'openai');
  assert.equal(inferModelFamily('gpt-4o-transcribe'), 'openai');

  // Google non-chat families; Qwen embedding/rerank/wan prefixes.
  assert.equal(inferModelFamily('text-embedding-004'), 'google');
  assert.equal(inferModelFamily('gemini-embedding-2'), 'google');
  assert.equal(inferModelFamily('imagen-4.0-generate-001'), 'google');
  assert.equal(inferModelFamily('veo-3.1-fast'), 'google');
  assert.equal(inferModelFamily('text-embedding-v4'), 'qwen');
  assert.equal(inferModelFamily('text-embedding-v3'), 'qwen');
  assert.equal(inferModelFamily('wanx2.1-t2i-plus'), 'qwen');
  assert.equal(inferModelFamily('wan2.2-t2v-plus'), 'qwen');
  assert.equal(inferModelFamily('gte-rerank-v2'), 'qwen');

  // ByteDance / Tencent / Xiaomi / Nvidia.
  assert.equal(inferModelFamily('doubao-embedding-vision-251215'), 'bytedance');
  assert.equal(inferModelFamily('doubao-seedream-5-0'), 'bytedance');
  assert.equal(inferModelFamily('doubao-seedance-2-5-260628'), 'bytedance');
  assert.equal(inferModelFamily('seedream-4-0'), 'bytedance');
  assert.equal(inferModelFamily('seedance-2-0'), 'bytedance');
  assert.equal(inferModelFamily('bytedance-model'), 'bytedance');
  assert.equal(inferModelFamily('hunyuan-large'), 'tencent');
  assert.equal(inferModelFamily('tencent-hunyuan'), 'tencent');
  assert.equal(inferModelFamily('mimo-v2.5-tts'), 'xiaomi');
  assert.equal(inferModelFamily('xiaomi-model'), 'xiaomi');
  assert.equal(inferModelFamily('nvidia/llama-nemotron-embed-vl-1b-v2'), 'nvidia');
  assert.equal(inferModelFamily('nvidia/rerank-qa-mistral-4b'), 'nvidia');
  assert.equal(inferModelFamily('nemotron-4'), 'nvidia');
  assert.equal(inferModelFamily('cosmos-transfer2_5-2b'), 'nvidia');
  assert.equal(inferModelFamily('magpie-tts-zeroshot'), 'nvidia');

  // Jina / Cohere / Voyage / BFL / Mistral / Zhipu / MiniMax / Step.
  assert.equal(inferModelFamily('jina-embeddings-v4'), 'jina');
  assert.equal(inferModelFamily('jina/rerank'), 'jina');
  assert.equal(inferModelFamily('cohere-embed'), 'cohere');
  assert.equal(inferModelFamily('embed-v4.0'), 'cohere');
  assert.equal(inferModelFamily('embed-multilingual-v3.0'), 'cohere');
  assert.equal(inferModelFamily('embed-english-v3.0'), 'cohere');
  assert.equal(inferModelFamily('rerank-v3.5'), 'cohere');
  assert.equal(inferModelFamily('rerank-multilingual-v3.0'), 'cohere');
  assert.equal(inferModelFamily('rerank-english-v3.0'), 'cohere');
  assert.equal(inferModelFamily('voyage-3.5'), 'voyage');
  assert.equal(inferModelFamily('voyage-multimodal-3'), 'voyage');
  assert.equal(inferModelFamily('rerank-2.5'), 'voyage');
  assert.equal(inferModelFamily('rerank-2'), 'voyage');
  assert.equal(inferModelFamily('flux-2-max'), 'bfl');
  assert.equal(inferModelFamily('flux.1-pro'), 'bfl');
  assert.equal(inferModelFamily('black-forest-labs/flux'), 'bfl');
  assert.equal(inferModelFamily('voxtral-mini-latest'), 'mistral');
  assert.equal(inferModelFamily('codestral-embed'), 'mistral');
  assert.equal(inferModelFamily('cogview-4'), 'zhipu');
  assert.equal(inferModelFamily('cogvideox-3'), 'zhipu');
  assert.equal(inferModelFamily('embedding-2'), 'zhipu');
  assert.equal(inferModelFamily('embedding-3'), 'zhipu');
  assert.equal(inferModelFamily('MiniMax-Hailuo-02'), 'minimax');
  assert.equal(inferModelFamily('speech-02-hd'), 'minimax');
  assert.equal(inferModelFamily('video-01'), 'minimax');
  assert.equal(inferModelFamily('stepaudio-2.5-asr'), 'step');
  assert.equal(inferModelFamily('step-tts-2'), 'step');

  // Unknown embeddings and unrelated IDs stay under `other`.
  assert.equal(inferModelFamily('BAAI/bge-m3'), 'other');
  assert.equal(inferModelFamily('bge-reranker-v2-m3'), 'other');
  assert.equal(inferModelFamily('meta-llama-4'), 'meta');
});

test('inferPresetModelType prefers explicit type, then output modality, then ID keywords', () => {
  assert.equal(
    inferPresetModelType({
      id: 'custom-model',
      modelType: 'video',
      modalities: { input: ['text'], output: ['image'] },
    }),
    'video',
  );
  assert.equal(
    inferPresetModelType({
      id: 'custom-model',
      modelType: 'bogus',
      modalities: { input: ['text'], output: ['audio'] },
    }),
    'audio',
  );
  assert.equal(
    inferPresetModelType({
      id: 'opaque-1',
      modalities: { input: ['text'], output: ['video'] },
    }),
    'video',
  );
  assert.equal(
    inferPresetModelType({
      id: 'opaque-2',
      modalities: { input: ['text', 'image'], output: ['image'] },
    }),
    'image',
  );

  assert.equal(inferPresetModelType({ id: 'text-embedding-3-large' }), 'embedding');
  assert.equal(inferPresetModelType({ id: 'BAAI/bge-m3' }), 'embedding');
  assert.equal(inferPresetModelType({ id: 'voyage-3.5' }), 'embedding');
  assert.equal(inferPresetModelType({ id: 'jina-clip-v2' }), 'embedding');
  assert.equal(inferPresetModelType({ id: 'BAAI/bge-reranker-v2-m3' }), 'rerank');
  assert.equal(inferPresetModelType({ id: 'jina-colbert-v2' }), 'rerank');

  assert.equal(inferPresetModelType({ id: 'whisper-1' }), 'audio');
  assert.equal(inferPresetModelType({ id: 'gpt-realtime-2.1' }), 'audio');
  assert.equal(inferPresetModelType({ id: 'gemini-3.5-live-translate-preview' }), 'audio');
  assert.equal(inferPresetModelType({ id: 'voxtral-mini-latest' }), 'audio');
  assert.equal(inferPresetModelType({ id: 'qwen3-asr-flash' }), 'audio');

  assert.equal(inferPresetModelType({ id: 'sora-2' }), 'video');
  assert.equal(inferPresetModelType({ id: 'veo-3.1' }), 'video');
  assert.equal(inferPresetModelType({ id: 'wan2.2-t2v-plus' }), 'video');
  assert.equal(inferPresetModelType({ id: 'MiniMax-Hailuo-02' }), 'video');

  assert.equal(inferPresetModelType({ id: 'dall-e-3' }), 'image');
  assert.equal(inferPresetModelType({ id: 'imagen-4.0' }), 'image');
  assert.equal(inferPresetModelType({ id: 'flux-2-max' }), 'image');
  assert.equal(inferPresetModelType({ id: 'doubao-seedream-5-0' }), 'image');
  assert.equal(inferPresetModelType({ id: 'wanx2.1-t2i-plus' }), 'image');
  assert.equal(inferPresetModelType({ id: 'cogview-4' }), 'image');

  assert.equal(inferPresetModelType({ id: 'gpt-5.1' }), 'chat');
  assert.equal(
    inferPresetModelType({
      id: 'xiaomi/mimo-v2-omni',
      modalities: { input: ['text', 'image', 'audio'], output: ['text'] },
    }),
    'chat',
  );
  assert.equal(
    inferPresetModelType({
      id: 'Qwen/Qwen3-Omni-30B-A3B-Thinking',
      modalities: { input: ['text', 'audio'], output: ['text'] },
    }),
    'chat',
  );
  assert.equal(
    inferPresetModelType({
      id: 'qwen-omni-turbo-realtime',
      modalities: { input: ['text', 'audio'], output: ['text', 'audio'] },
    }),
    'audio',
  );
  assert.equal(
    inferPresetModelType({ id: 'decider', modelType: 'systemone' }),
    'systemone',
  );
  assert.equal(
    inferPresetModelType({ id: 'decision-x', modelType: 'decisions' }),
    'decisions',
  );
});

test('resolveModelRouteDeveloper prefers an explicit developer over ID, displayName and single channel', () => {
  const providerNames = new Map([
    ['qoder', 'Qoder'],
    ['custom-1', 'My Custom'],
  ]);

  assert.equal(
    resolveModelRouteDeveloper({ modelId: 'dfmodel', developer: 'deepseek' }, providerNames),
    'deepseek',
  );
  assert.equal(
    resolveModelRouteDeveloper({ modelId: 'dfmodel', developer: 'DeepSeek' }, providerNames),
    'deepseek',
  );
  assert.equal(
    resolveModelRouteDeveloper({ modelId: 'dfmodel', developer: 'my-gateway' }, providerNames),
    'my-gateway',
  );
  assert.equal(resolveModelRouteDeveloper({ modelId: 'claude-sonnet-4-6' }), 'anthropic');
  assert.equal(
    resolveModelRouteDeveloper(
      { modelId: 'dfmodel', displayName: 'DeepSeek-Flash', targets: [{ providerId: 'qoder' }] },
      providerNames,
    ),
    'deepseek',
  );
  assert.equal(
    resolveModelRouteDeveloper(
      { modelId: 'fast', displayName: 'Fast', targets: [{ providerId: 'qoder' }] },
      providerNames,
    ),
    'Qoder',
  );
  assert.equal(
    resolveModelRouteDeveloper(
      {
        modelId: 'fast',
        displayName: 'Fast',
        targets: [{ providerId: 'qoder' }, { providerId: 'custom-1' }],
      },
      providerNames,
    ),
    'other',
  );
  assert.equal(resolveModelRouteDeveloper({ modelId: 'dfmodel' }), 'other');
  assert.equal(resolveModelRouteDeveloper({ modelId: 'dfmodel', developer: '   ' }), 'other');
});

test('inferImportedModelDeveloper falls back from modelId to displayName to providerName', () => {
  assert.equal(
    inferImportedModelDeveloper({
      modelId: 'claude-sonnet-4-6',
      displayName: 'Fast',
      providerName: 'Qoder',
    }),
    'anthropic',
  );
  assert.equal(
    inferImportedModelDeveloper({
      modelId: 'dfmodel',
      displayName: 'DeepSeek-Flash',
      providerName: 'Qoder',
    }),
    'deepseek',
  );
  assert.equal(
    inferImportedModelDeveloper({
      modelId: 'ultimate',
      displayName: 'Ultimate',
      providerName: 'Qoder',
    }),
    'Qoder',
  );
  assert.equal(
    inferImportedModelDeveloper({
      modelId: 'fast',
      displayName: 'Fast',
      providerName: 'DeepSeek',
    }),
    'deepseek',
  );
  assert.equal(
    inferImportedModelDeveloper({
      modelId: 'fast',
      displayName: 'Fast',
      providerName: '   ',
    }),
    undefined,
  );
});

test('groupModelRoutesByFamily keeps a stable developer order', () => {
  const routes = [
    { modelId: 'gpt-5' },
    { modelId: 'claude-sonnet-4-6' },
    { modelId: 'unknown-model' },
    { modelId: 'glm-4.6' },
    { modelId: 'claude-haiku-4-5' },
  ];

  const groups = groupModelRoutesByFamily(routes);

  assert.deepEqual(
    groups.map((group) => group.developer),
    ['anthropic', 'openai', 'zhipu', 'other'],
  );
  assert.deepEqual(
    groups[0].routes.map((route) => route.modelId),
    ['claude-sonnet-4-6', 'claude-haiku-4-5'],
  );
  assert.equal(groups[1].routes[0].modelId, 'gpt-5');
});

test('groupModelRoutesByFamily sorts custom developers before the other bucket', () => {
  const groups = groupModelRoutesByFamily([
    { modelId: 'custom-model', developer: 'zzz-custom' },
    { modelId: 'claude-x' },
    { modelId: 'unknown-model', developer: 'other' },
    { modelId: 'custom-model', developer: 'Alpha Custom' },
    { modelId: 'gpt-x' },
  ]);

  assert.deepEqual(
    groups.map((group) => group.developer),
    ['anthropic', 'openai', 'Alpha Custom', 'zzz-custom', 'other'],
  );
});

test('inferPluginProtocolLabel prefers the model npm over the provider default', () => {
  const provider = {
    npm: '@ai-sdk/openai-compatible',
    models: [
      { id: 'claude-rule', apiId: 'claude-rule-api', npm: '@ai-sdk/anthropic' },
      { id: 'responses-rule', apiId: 'responses-rule-api', npm: '@ai-sdk/openai' },
      { id: 'gemini-rule', apiId: 'gemini-rule-api', npm: '@ai-sdk/google' },
      { id: 'empty-npm', apiId: 'empty-npm-api', npm: '' },
    ],
  };

  assert.equal(inferPluginProtocolLabel(provider, 'claude-rule'), 'Anthropic');
  assert.equal(inferPluginProtocolLabel(provider, 'claude-rule-api'), 'Anthropic');
  assert.equal(inferPluginProtocolLabel(provider, 'responses-rule'), 'Responses');
  assert.equal(inferPluginProtocolLabel(provider, 'gemini-rule'), 'Gemini');
  assert.equal(inferPluginProtocolLabel(provider, 'empty-npm'), 'OpenAI Chat');
  assert.equal(inferPluginProtocolLabel(provider, 'not-in-catalog'), 'OpenAI Chat');
  assert.equal(inferPluginProtocolLabel(null, 'claude-rule'), null);
});

test('deriveModelRouterEndpoints splits the unified URL into protocol entry points', () => {
  const expected = {
    openai: 'http://127.0.0.1:7777/plugin/model-router/v1',
    anthropic: 'http://127.0.0.1:7777/plugin/model-router',
    gemini: 'http://127.0.0.1:7777/plugin/model-router/v1beta',
  };

  assert.deepEqual(
    deriveModelRouterEndpoints('http://127.0.0.1:7777/plugin/model-router/v1'),
    expected,
  );
  assert.deepEqual(
    deriveModelRouterEndpoints('http://127.0.0.1:7777/plugin/model-router/v1/'),
    expected,
  );
  assert.equal(deriveModelRouterEndpoints(''), null);
  assert.equal(deriveModelRouterEndpoints(null), null);
});

test('deriveModelRouterEndpoints serves short root endpoints when root compatibility is on', () => {
  assert.deepEqual(
    deriveModelRouterEndpoints('http://127.0.0.1:7777/plugin/model-router/v1', null, true),
    {
      openai: 'http://127.0.0.1:7777/v1',
      anthropic: 'http://127.0.0.1:7777',
      gemini: 'http://127.0.0.1:7777/v1beta',
    },
  );
  // Explicit false keeps the plugin-prefixed endpoints.
  assert.deepEqual(
    deriveModelRouterEndpoints('http://127.0.0.1:7777/plugin/model-router/v1', null, false),
    {
      openai: 'http://127.0.0.1:7777/plugin/model-router/v1',
      anthropic: 'http://127.0.0.1:7777/plugin/model-router',
      gemini: 'http://127.0.0.1:7777/plugin/model-router/v1beta',
    },
  );
  // A reverse-proxy sub-path in publicUrl is preserved on the root endpoints.
  assert.deepEqual(
    deriveModelRouterEndpoints(
      'http://127.0.0.1:7777/plugin/model-router/v1',
      'https://box.example.com/ai-toolbox/',
      true,
    ),
    {
      openai: 'https://box.example.com/ai-toolbox/v1',
      anthropic: 'https://box.example.com/ai-toolbox',
      gemini: 'https://box.example.com/ai-toolbox/v1beta',
    },
  );
  // Trailing slashes and IPv6 hosts stay normalized.
  assert.deepEqual(
    deriveModelRouterEndpoints('http://[::1]:7777/plugin/model-router/v1/', null, true),
    {
      openai: 'http://[::1]:7777/v1',
      anthropic: 'http://[::1]:7777',
      gemini: 'http://[::1]:7777/v1beta',
    },
  );
  // Relative router paths fall back to host-root paths.
  assert.deepEqual(
    deriveModelRouterEndpoints('/plugin/model-router/v1', null, true),
    {
      openai: '/v1',
      anthropic: '/',
      gemini: '/v1beta',
    },
  );
  // Malformed absolute URLs produce no endpoints in root compat mode.
  assert.equal(deriveModelRouterEndpoints('not a url', null, true), null);
  assert.equal(deriveModelRouterEndpoints('', null, true), null);
});

const routeFixture = (patch: {
  id: string;
  modelId: string;
  displayName?: string;
  developer?: string;
  modelType?: string;
  remark?: string;
  enabled?: boolean;
  providerId: string;
  targetModel: string;
}) => ({
  id: patch.id,
  modelId: patch.modelId,
  displayName: patch.displayName ?? '',
  developer: patch.developer,
  modelType: patch.modelType,
  remark: patch.remark,
  enabled: patch.enabled ?? true,
  targets: [{ providerId: patch.providerId, targetModel: patch.targetModel }],
});

test('filterModelRoutes searches model ID, display name, channel ID/name and target model', () => {
  const routes = [
    routeFixture({
      id: 'route-claude',
      modelId: 'claude-proxy',
      displayName: 'Sonnet Proxy',
      providerId: 'anthropic-main',
      targetModel: 'claude-sonnet-4-5',
    }),
    routeFixture({
      id: 'route-gpt',
      modelId: 'gpt-5',
      enabled: false,
      providerId: 'openai-main',
      targetModel: 'gpt-5.1',
    }),
  ];
  const providerNameById = new Map([
    ['anthropic-main', 'Claude 主渠道'],
    ['openai-main', 'OpenAI 主渠道'],
  ]);
  const search = (value: string) => filterModelRoutes(routes, {
    search: value,
    providerNameById,
  }).map((route) => route.id);

  assert.deepEqual(search('claude-proxy'), ['route-claude']);
  assert.deepEqual(search('sonnet proxy'), ['route-claude']);
  assert.deepEqual(search('openai-main'), ['route-gpt']);
  assert.deepEqual(search('claude 主渠道'), ['route-claude']);
  assert.deepEqual(search('gpt-5.1'), ['route-gpt']);
  assert.deepEqual(search('CLAUDE-SONNET-4-5'), ['route-claude']);
  assert.deepEqual(search(''), ['route-claude', 'route-gpt']);
});

test('filterModelRoutes matches developer, model type and remark', () => {
  const routes = [
    routeFixture({
      id: 'route-ds',
      modelId: 'm-one',
      developer: 'deepseek',
      modelType: 'chat',
      remark: '低价通道',
      providerId: 'deepseek-main',
      targetModel: 'm-one-upstream',
    }),
    routeFixture({
      id: 'route-vector',
      modelId: 'm-two',
      developer: 'deepseek',
      modelType: 'embedding',
      remark: '向量模型',
      providerId: 'embed-main',
      targetModel: 'm-two-upstream',
    }),
    routeFixture({
      id: 'route-custom',
      modelId: 'm-three',
      developer: 'My Gateway',
      modelType: 'chat',
      providerId: 'custom-main',
      targetModel: 'm-three-upstream',
    }),
  ];
  const search = (value: string) => filterModelRoutes(routes, { search: value })
    .map((route) => route.id);

  assert.deepEqual(search('deepseek'), ['route-ds', 'route-vector']);
  assert.deepEqual(search('embedding'), ['route-vector']);
  assert.deepEqual(search('向量模型'), ['route-vector']);
  assert.deepEqual(search('my gateway'), ['route-custom']);
});

test('MODEL_ROUTE_DEVELOPER_ORDER appends non-chat vendors before other', () => {
  assert.deepEqual(
    [...MODEL_ROUTE_DEVELOPER_ORDER],
    [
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
    ],
  );
  assert.equal(MODEL_DEVELOPER_BRAND.bytedance, 'ByteDance');
  assert.equal(MODEL_DEVELOPER_BRAND.tencent, 'Tencent');
  assert.equal(MODEL_DEVELOPER_BRAND.xiaomi, 'Xiaomi');
  assert.equal(MODEL_DEVELOPER_BRAND.nvidia, 'Nvidia');
  assert.equal(MODEL_DEVELOPER_BRAND.cohere, 'Cohere');
  assert.equal(MODEL_DEVELOPER_BRAND.jina, 'Jina');
  assert.equal(MODEL_DEVELOPER_BRAND.voyage, 'Voyage');
  assert.equal(MODEL_DEVELOPER_BRAND.bfl, 'BFL');

  const t = ((key: string) => key) as unknown as TFunction;
  for (const developer of [
    'bytedance',
    'tencent',
    'xiaomi',
    'nvidia',
    'cohere',
    'jina',
    'voyage',
    'bfl',
  ]) {
    assert.equal(
      modelRouteDeveloperLabel(developer, t),
      `plugins.routes.developer.${developer}`,
    );
  }
  assert.equal(modelRouteDeveloperLabel('My Gateway', t), 'My Gateway');
});

test('MODEL_ROUTE_MODEL_TYPES and labels cover all eight route kinds', () => {
  assert.deepEqual(
    [...MODEL_ROUTE_MODEL_TYPES],
    ['chat', 'embedding', 'rerank', 'image', 'video', 'audio', 'systemone', 'decisions'],
  );
  const t = ((key: string) => key) as unknown as TFunction;
  assert.equal(modelRouteModelTypeLabel('chat', t), 'plugins.routes.modelType.chat');
  assert.equal(modelRouteModelTypeLabel('embedding', t), 'plugins.routes.modelType.embedding');
  assert.equal(modelRouteModelTypeLabel('rerank', t), 'plugins.routes.modelType.rerank');
  assert.equal(modelRouteModelTypeLabel('image', t), 'plugins.routes.modelType.image');
  assert.equal(modelRouteModelTypeLabel('video', t), 'plugins.routes.modelType.video');
  assert.equal(modelRouteModelTypeLabel('audio', t), 'plugins.routes.modelType.audio');
  assert.equal(
    modelRouteModelTypeLabel('systemone', t),
    'plugins.routes.modelType.systemone',
  );
  assert.equal(
    modelRouteModelTypeLabel('decisions', t),
    'plugins.routes.modelType.decisions',
  );
  assert.equal(modelRouteModelTypeLabel('custom-kind', t), 'custom-kind');
  assert.equal(normalizeModelRouteModelType(undefined), 'chat');
  assert.equal(normalizeModelRouteModelType('  '), 'chat');
  assert.equal(normalizeModelRouteModelType(' video '), 'video');
});

test('collectModelRouteModelTypeOptions counts routes and filterModelRoutes filters by type', () => {
  const routes = [
    routeFixture({
      id: 'video-1',
      modelId: 'video-model',
      modelType: 'video',
      providerId: 'p-video',
      targetModel: 'video-upstream',
    }),
    routeFixture({
      id: 'audio-1',
      modelId: 'audio-model',
      modelType: 'audio',
      providerId: 'p-audio',
      targetModel: 'audio-upstream',
    }),
    routeFixture({
      id: 'systemone-1',
      modelId: 'jev-model',
      modelType: 'systemone',
      providerId: 'p-jev',
      targetModel: 'jev-upstream',
    }),
    routeFixture({
      id: 'decisions-1',
      modelId: 'decision-a',
      modelType: 'decisions',
      providerId: 'p-dec',
      targetModel: 'dec-a',
    }),
    routeFixture({
      id: 'decisions-2',
      modelId: 'decision-b',
      modelType: 'decisions',
      providerId: 'p-dec',
      targetModel: 'dec-b',
    }),
    routeFixture({
      id: 'chat-default',
      modelId: 'chat-model',
      providerId: 'p-chat',
      targetModel: 'chat-upstream',
    }),
    routeFixture({
      id: 'legacy',
      modelId: 'legacy-model',
      modelType: 'legacy',
      providerId: 'p-legacy',
      targetModel: 'legacy-upstream',
    }),
  ];

  assert.deepEqual(collectModelRouteModelTypeOptions(routes), [
    { modelType: 'chat', count: 1 },
    { modelType: 'video', count: 1 },
    { modelType: 'audio', count: 1 },
    { modelType: 'systemone', count: 1 },
    { modelType: 'decisions', count: 2 },
    { modelType: 'legacy', count: 1 },
  ]);
  assert.deepEqual(
    filterModelRoutes(routes, { modelType: 'decisions' }).map((route) => route.id),
    ['decisions-1', 'decisions-2'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { modelType: 'video' }).map((route) => route.id),
    ['video-1'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { modelType: 'audio' }).map((route) => route.id),
    ['audio-1'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { modelType: 'systemone' }).map((route) => route.id),
    ['systemone-1'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { modelType: 'chat' }).map((route) => route.id),
    ['chat-default'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { modelType: 'legacy' }).map((route) => route.id),
    ['legacy'],
  );
  assert.deepEqual(filterModelRoutes(routes, { modelType: 'audio', search: 'zzz' }), []);
});

test('filterModelRoutes applies the enabled and disabled status segments', () => {
  const routes = [
    routeFixture({ id: 'on', modelId: 'm-on', providerId: 'p1', targetModel: 'm-on' }),
    routeFixture({
      id: 'off',
      modelId: 'm-off',
      enabled: false,
      providerId: 'p2',
      targetModel: 'm-off',
    }),
  ];

  assert.deepEqual(
    filterModelRoutes(routes, { status: 'enabled' }).map((route) => route.id),
    ['on'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { status: 'disabled' }).map((route) => route.id),
    ['off'],
  );
  assert.equal(filterModelRoutes(routes, { status: 'all' }).length, 2);
});

test('collectModelRouteProviderOptions counts each channel once per route and sorts by label', () => {
  const routes = [
    { targets: [{ providerId: 'beta' }, { providerId: 'beta' }] },
    { targets: [{ providerId: 'alpha' }, { providerId: 'beta' }] },
    { targets: [{ providerId: 'gamma' }, { providerId: '  ' }] },
  ];
  const providerNameById = new Map([
    ['beta', 'Beta Channel'],
    ['alpha', 'alpha relay'],
  ]);

  const options = collectModelRouteProviderOptions(routes, providerNameById);

  assert.deepEqual(
    options.map((option) => [option.id, option.label, option.count]),
    [
      ['alpha', 'alpha relay', 1],
      ['beta', 'Beta Channel', 2],
      ['gamma', 'gamma', 1],
    ],
  );
  assert.equal(options[0].searchText, 'alpha relay alpha');
  assert.equal(options[2].searchText, 'gamma');
  assert.deepEqual(collectModelRouteProviderOptions([]), []);
});

test('collectModelRouteTagOptions counts a tag once per route across target channels', () => {
  const routes = [
    { targets: [{ providerId: 'p1' }, { providerId: 'p2' }] },
    { targets: [{ providerId: 'p2' }] },
    { targets: [{ providerId: 'missing' }] },
  ];
  const providerTagsById = new Map([
    ['p1', ['fast', '国模']],
    ['p2', ['国模', ' stable ', '']],
  ]);

  const options = collectModelRouteTagOptions(routes, providerTagsById);

  assert.deepEqual(
    Object.fromEntries(options.map((option) => [option.tag, option.count])),
    { fast: 1, stable: 2, 国模: 2 },
  );
  assert.deepEqual(
    collectModelRouteTagOptions(
      [{ targets: [{ providerId: 'p' }] }],
      new Map([['p', ['beta', 'alpha']]]),
    ).map((option) => option.tag),
    ['alpha', 'beta'],
  );
  assert.deepEqual(
    collectModelRouteTagOptions([{ targets: [{ providerId: 'p' }] }], new Map()),
    [],
  );
});

test('filterModelRoutes supports multi-select statuses, channel and tag filters', () => {
  const routes = [
    {
      id: 'both',
      modelId: 'm-both',
      displayName: '',
      enabled: true,
      targets: [
        { providerId: 'p1', targetModel: 't1' },
        { providerId: 'p2', targetModel: 't2' },
      ],
    },
    {
      id: 'off',
      modelId: 'm-off',
      displayName: '',
      enabled: false,
      targets: [{ providerId: 'p2', targetModel: 't3' }],
    },
    {
      id: 'other',
      modelId: 'm-other',
      displayName: '',
      enabled: false,
      targets: [{ providerId: 'p3', targetModel: 't4' }],
    },
  ];
  const providerNameById = new Map([
    ['p1', '国模渠道'],
    ['p2', '备用'],
    ['p3', '其他'],
  ]);
  const providerTagsById = new Map([
    ['p1', ['国模', 'fast']],
    ['p2', ['国模']],
    ['p3', ['极速']],
  ]);

  assert.deepEqual(
    filterModelRoutes(routes, { statuses: ['enabled'] }).map((route) => route.id),
    ['both'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { statuses: ['disabled'] }).map((route) => route.id),
    ['off', 'other'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { statuses: ['enabled', 'disabled'] }).map((route) => route.id),
    ['both', 'off', 'other'],
  );
  // An empty multi-select falls back to the legacy single status option.
  assert.deepEqual(
    filterModelRoutes(routes, { status: 'disabled', statuses: [] }).map((route) => route.id),
    ['off', 'other'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { providerId: 'p2' }).map((route) => route.id),
    ['both', 'off'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { tag: 'fast', providerTagsById }).map((route) => route.id),
    ['both'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { tag: '国模', providerTagsById }).map((route) => route.id),
    ['both', 'off'],
  );
  // Combined filters are ANDed together.
  assert.deepEqual(
    filterModelRoutes(routes, {
      statuses: ['disabled'],
      providerId: 'p2',
      tag: '国模',
      providerTagsById,
    }).map((route) => route.id),
    ['off'],
  );
  // Search matches channel tags as well, with or without the channel name.
  assert.deepEqual(
    filterModelRoutes(routes, {
      search: '极速',
      providerNameById,
      providerTagsById,
    }).map((route) => route.id),
    ['other'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { search: '极速', providerNameById }).map((route) => route.id),
    [],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { search: '国模', providerNameById, providerTagsById })
      .map((route) => route.id),
    ['both', 'off'],
  );
});

test('filterModelRoutes trims target provider ids when matching a channel filter', () => {
  const routes = [
    {
      id: 'padded-target',
      modelId: 'm-padded',
      displayName: '',
      enabled: true,
      targets: [{ providerId: '  p2  ', targetModel: 't1' }],
    },
    {
      id: 'plain-target',
      modelId: 'm-plain',
      displayName: '',
      enabled: true,
      targets: [{ providerId: 'p3', targetModel: 't2' }],
    },
  ];

  assert.deepEqual(
    filterModelRoutes(routes, { providerId: 'p2' }).map((route) => route.id),
    ['padded-target'],
  );
  assert.deepEqual(
    filterModelRoutes(routes, { providerId: '  p3  ' }).map((route) => route.id),
    ['plain-target'],
  );
});

test('normalizeModelRouteColumnVisibility restores defaults for missing or invalid fields', () => {
  assert.deepEqual(
    normalizeModelRouteColumnVisibility(null),
    DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY,
  );
  assert.deepEqual(
    normalizeModelRouteColumnVisibility([]),
    DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY,
  );
  assert.deepEqual(
    normalizeModelRouteColumnVisibility({
      modelId: false,
      strategy: 'yes',
      associatedChannels: true,
    }),
    {
      modelId: false,
      strategy: true,
      associatedChannels: true,
      enabled: true,
    },
  );
  assert.equal(
    normalizeModelRouteColumnVisibility({ enabled: false }).enabled,
    false,
  );
});

test('buildModelRouteTableGridLayout includes visible tracks and shrinks minWidth', () => {
  assert.deepEqual(
    [...MODEL_ROUTE_OPTIONAL_COLUMNS],
    ['modelId', 'strategy', 'associatedChannels', 'enabled'],
  );

  const full = buildModelRouteTableGridLayout(DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY);
  assert.equal(
    full.gridTemplateColumns,
    '24px minmax(140px, 1.15fr) minmax(160px, 1.35fr) minmax(120px, 0.9fr) '
      + 'minmax(82px, 0.55fr) 48px 104px',
  );
  assert.equal(full.minWidth, 762);

  const compact = buildModelRouteTableGridLayout({
    ...DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY,
    modelId: false,
    enabled: false,
  });
  assert.equal(
    compact.gridTemplateColumns,
    '24px minmax(140px, 1.15fr) minmax(120px, 0.9fr) minmax(82px, 0.55fr) 104px',
  );
  assert.equal(compact.minWidth, 24 + 140 + 120 + 82 + 104 + 24 + 4 * 10);
  assert.ok(compact.minWidth < full.minWidth);

  const minimal = buildModelRouteTableGridLayout({
    modelId: false,
    strategy: false,
    associatedChannels: false,
    enabled: false,
  });
  assert.equal(minimal.gridTemplateColumns, '24px minmax(140px, 1.15fr) 104px');
  assert.equal(minimal.minWidth, 24 + 140 + 104 + 24 + 2 * 10);
  assert.ok(minimal.minWidth < compact.minWidth);
});

test('buildModelRouteTableGridLayout applies and clamps custom column widths', () => {
  assert.deepEqual(
    Object.fromEntries(
      Object.entries(MODEL_ROUTE_TABLE_COLUMN_SPECS).map(([key, spec]) => [key, spec.minWidth]),
    ),
    {
      name: 84,
      modelId: 88,
      strategy: 72,
      associatedChannels: 56,
      enabled: 38,
      actions: 72,
    },
  );

  const defaults = buildModelRouteTableGridLayout(DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY);
  assert.deepEqual(
    buildModelRouteTableGridLayout(DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY, {}),
    defaults,
  );
  // Default (uncustomized) minWidth keeps the original baseline.
  assert.equal(defaults.minWidth, 762);

  const customized = buildModelRouteTableGridLayout(DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY, {
    name: 240,
    modelId: 50,
    actions: 150,
  });
  assert.equal(
    customized.gridTemplateColumns,
    '24px 240px 88px minmax(120px, 0.9fr) minmax(82px, 0.55fr) 48px 150px',
  );
  assert.equal(
    customized.minWidth,
    24 + 240 + 88 + 120 + 82 + 48 + 150 + 24 + 6 * 10,
  );

  const clampedToMax = buildModelRouteTableGridLayout(DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY, {
    name: 9999,
    actions: 9999,
  });
  assert.equal(
    clampedToMax.gridTemplateColumns,
    '24px 1200px minmax(160px, 1.35fr) minmax(120px, 0.9fr) minmax(82px, 0.55fr) 48px 1200px',
  );
  assert.equal(
    clampedToMax.minWidth,
    24 + 1200 + 160 + 120 + 82 + 48 + 1200 + 24 + 6 * 10,
  );
});

test('buildModelRouteTableGridLayout shrinks fixed and action columns down to their drag lower bounds', () => {
  const defaults = buildModelRouteTableGridLayout(DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY);
  const shrunk = buildModelRouteTableGridLayout(DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY, {
    name: 84,
    modelId: 88,
    strategy: 72,
    associatedChannels: 56,
    enabled: 38,
    actions: 72,
  });
  assert.equal(shrunk.gridTemplateColumns, '24px 84px 88px 72px 56px 38px 72px');
  assert.equal(
    shrunk.minWidth,
    24 + 84 + 88 + 72 + 56 + 38 + 72 + 24 + 6 * 10,
  );
  assert.ok(shrunk.minWidth < defaults.minWidth);

  const belowLowerBound = buildModelRouteTableGridLayout(DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY, {
    name: 10,
    modelId: 10,
    strategy: 10,
    associatedChannels: 10,
    enabled: 10,
    actions: 10,
  });
  assert.equal(belowLowerBound.gridTemplateColumns, shrunk.gridTemplateColumns);
  assert.equal(belowLowerBound.minWidth, shrunk.minWidth);
});

test('buildModelRouteTableGridLayout ignores hidden and fixed-select column widths', () => {
  const hiddenColumns = buildModelRouteTableGridLayout(
    {
      ...DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY,
      modelId: false,
      enabled: false,
    },
    { modelId: 500, enabled: 400, strategy: 200 },
  );
  assert.equal(
    hiddenColumns.gridTemplateColumns,
    '24px minmax(140px, 1.15fr) 200px minmax(82px, 0.55fr) 104px',
  );
  assert.equal(hiddenColumns.minWidth, 24 + 140 + 200 + 82 + 104 + 24 + 4 * 10);

  const fixedSelect = buildModelRouteTableGridLayout(
    DEFAULT_MODEL_ROUTE_COLUMN_VISIBILITY,
    { select: 200, name: 300 } as unknown as ColumnWidthsMap<ModelRouteResizableColumnKey>,
  );
  assert.equal(
    fixedSelect.gridTemplateColumns,
    '24px 300px minmax(160px, 1.35fr) minmax(120px, 0.9fr) minmax(82px, 0.55fr) 48px 104px',
  );
  assert.equal(
    fixedSelect.minWidth,
    24 + 300 + 160 + 120 + 82 + 48 + 104 + 24 + 6 * 10,
  );
});

test('sortModelRouteTargets orders by priority asc, then weight desc, keeping ties stable', () => {
  const original = [
    { id: 'p1-w100', priority: 1, weight: 100, enabled: true },
    { id: 'p0-w50-a', priority: 0, weight: 50, enabled: true },
    { id: 'p0-w200-off', priority: 0, weight: 200, enabled: false },
    { id: 'p0-w50-b', priority: 0, weight: 50, enabled: true },
    { id: 'p1-w300', priority: 1, weight: 300, enabled: true },
  ];

  const sorted = sortModelRouteTargets(original);

  assert.deepEqual(
    sorted.map((target) => target.id),
    ['p0-w200-off', 'p0-w50-a', 'p0-w50-b', 'p1-w300', 'p1-w100'],
  );
  // Does not mutate the caller's array.
  assert.deepEqual(
    original.map((target) => target.id),
    ['p1-w100', 'p0-w50-a', 'p0-w200-off', 'p0-w50-b', 'p1-w300'],
  );
});

test('getNextModelRouteTargetDefaults inherits the last rule priority and weight', () => {
  assert.deepEqual(getNextModelRouteTargetDefaults([]), { priority: 0, weight: 100 });
  assert.deepEqual(
    getNextModelRouteTargetDefaults([
      { priority: 0, weight: 200 },
      { priority: 1, weight: 50 },
    ]),
    { priority: 1, weight: 50 },
  );
  // Appending with the inherited values keeps the new entry at the end after sorting.
  const existing = [
    { id: 'first', priority: 0, weight: 100 },
    { id: 'second', priority: 1, weight: 100 },
  ];
  const appended = [
    ...existing,
    { id: 'added', ...getNextModelRouteTargetDefaults(existing) },
  ];
  assert.deepEqual(
    sortModelRouteTargets(appended).map((target) => target.id),
    ['first', 'second', 'added'],
  );
});

test('computePriorityWeightPreview groups by priority and ignores disabled weight', () => {
  const targets = [
    { id: 'priority-one-off', priority: 1, weight: 100, enabled: false },
    { id: 'first', priority: 0, weight: 100, enabled: true },
    { id: 'second', priority: 0, weight: 50, enabled: true },
    { id: 'disabled', priority: 0, weight: 100, enabled: false },
  ];

  const groups = computePriorityWeightPreview(targets);

  assert.deepEqual(groups.map((group) => group.priority), [0, 1]);
  assert.equal(groups[0].totalEnabledWeight, 150);
  assert.deepEqual(
    groups[0].entries.map((entry) => [entry.target.id, entry.percent]),
    [
      ['first', 67],
      ['second', 33],
      ['disabled', null],
    ],
  );
  assert.equal(groups[1].totalEnabledWeight, 0);
  assert.equal(groups[1].entries[0].percent, null);
});

test('filterModelRoutePreviewGroups filters by channel name, id and upstream model', () => {
  const groups = computePriorityWeightPreview([
    { key: 'a', providerId: 'custom-alpha', targetModel: 'gpt-4o', priority: 0, weight: 100, enabled: true },
    { key: 'b', providerId: 'custom-beta', targetModel: 'claude-3', priority: 0, weight: 100, enabled: true },
    { key: 'c', providerId: 'custom-alpha', targetModel: 'o3-mini', priority: 1, weight: 100, enabled: true },
  ]);
  const providerNames = new Map([
    ['custom-alpha', 'Alpha Relay'],
    ['custom-beta', 'Beta Relay'],
  ]);

  const byName = filterModelRoutePreviewGroups(groups, 'alpha', providerNames);
  assert.deepEqual(byName.map((group) => group.priority), [0, 1]);
  assert.deepEqual(
    byName[0].entries.map((entry) => entry.target.key),
    ['a'],
  );
  // Percentages stay relative to every enabled rule in the group.
  assert.equal(byName[0].entries[0].percent, 50);

  assert.deepEqual(
    filterModelRoutePreviewGroups(groups, 'CLAUDE', providerNames)
      .map((group) => group.entries.map((entry) => entry.target.key)),
    [['b']],
  );
  assert.deepEqual(
    filterModelRoutePreviewGroups(groups, 'custom-alpha', providerNames)
      .map((group) => group.entries.length),
    [1, 1],
  );
  assert.deepEqual(filterModelRoutePreviewGroups(groups, 'missing', providerNames), []);
  assert.equal(filterModelRoutePreviewGroups(groups, '  ', providerNames).length, 2);
});

test('countAvailableRouteChannels deduplicates enabled, existing, signed-in channels', () => {
  const targets = [
    { providerId: 'p1', enabled: true },
    { providerId: 'p1', enabled: true },
    { providerId: 'p2', enabled: true },
    { providerId: 'p3', enabled: false },
    { providerId: 'p4', enabled: true },
  ];

  assert.equal(
    countAvailableRouteChannels(
      targets,
      new Set(['p1', 'p2', 'p3', 'p4']),
      { p1: 2, p3: 1, p4: 1 },
    ),
    2,
  );
  assert.equal(countAvailableRouteChannels(targets, new Set(), {}), 0);
});

test('countAvailableRouteChannels treats accountless custom channels as usable', () => {
  const targets = [
    { providerId: 'custom-enabled', enabled: true },
    { providerId: 'custom-enabled', enabled: true },
    { providerId: 'custom-disabled', enabled: true },
    { providerId: 'plugin-empty', enabled: true },
  ];

  assert.equal(
    countAvailableRouteChannels(
      targets,
      new Set(['custom-enabled', 'custom-disabled', 'plugin-empty']),
      {},
      new Set(['custom-enabled', 'custom-disabled']),
    ),
    2,
  );
  // An accountless channel that is no longer in the merged list is not usable.
  assert.equal(
    countAvailableRouteChannels(
      targets,
      new Set(['plugin-empty']),
      {},
      new Set(['custom-enabled', 'custom-disabled']),
    ),
    0,
  );
});

const channelAvailabilityFixture = (): ModelRouteChannelAvailability => ({
  providerIdSet: new Set(['plugin-ready', 'plugin-no-accounts', 'custom-on', 'custom-off']),
  disabledCustomChannelIds: new Set(['custom-off']),
  enabledCustomChannelIds: new Set(['custom-on']),
  enabledAccountCountByProvider: { 'plugin-ready': 2, 'plugin-no-accounts': 0 },
});

test('resolveModelRouteTargetChannelStatus covers available, disabled, empty and missing channels', () => {
  const availability = channelAvailabilityFixture();

  assert.equal(resolveModelRouteTargetChannelStatus('plugin-ready', availability), 'available');
  assert.equal(resolveModelRouteTargetChannelStatus('custom-on', availability), 'available');
  assert.equal(
    resolveModelRouteTargetChannelStatus('custom-off', availability),
    'channel_disabled',
  );
  assert.equal(
    resolveModelRouteTargetChannelStatus('plugin-no-accounts', availability),
    'no_enabled_accounts',
  );
  assert.equal(resolveModelRouteTargetChannelStatus('plugin-gone', availability), 'missing');
  // A disabled custom channel stays "disabled" even after it drops out of the
  // merged list (e.g. the plugin host stopped returning it).
  assert.equal(
    resolveModelRouteTargetChannelStatus('custom-off', {
      ...availability,
      providerIdSet: new Set(['plugin-ready']),
    }),
    'channel_disabled',
  );
});

test('countRouteChannelAvailability deduplicates channels and ignores disabled rules', () => {
  const availability = channelAvailabilityFixture();
  const targets = [
    { providerId: 'plugin-ready', enabled: true },
    { providerId: 'plugin-ready', enabled: true },
    { providerId: 'custom-on', enabled: true },
    { providerId: 'custom-off', enabled: true },
    { providerId: 'plugin-no-accounts', enabled: true },
    { providerId: 'plugin-gone', enabled: true },
    { providerId: 'plugin-gone', enabled: false },
    { providerId: 'plugin-no-accounts', enabled: false },
  ];

  assert.deepEqual(countRouteChannelAvailability(targets, availability), {
    availableCount: 2,
    unavailableChannelCount: 3,
  });
  assert.deepEqual(countRouteChannelAvailability([], availability), {
    availableCount: 0,
    unavailableChannelCount: 0,
  });
});

const providerModelFixture = (
  id: string,
  apiId = id,
): PluginProviderModel => ({
  id,
  name: id,
  npm: '',
  url: '',
  apiId,
  context: 0,
  input: 0,
  output: 0,
  reasoning: false,
  image: false,
  imageSaid: false,
  inputs: [],
  inputsSaid: false,
  outputs: [],
  outputsSaid: false,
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
});

test('buildModelRouteProviderModelIds collects ids and apiIds and skips errors or empty lists', () => {
  const map = buildModelRouteProviderModelIds([
    {
      id: 'plugin-ready',
      listError: '',
      models: [
        providerModelFixture('gpt-5', 'gpt-5-upstream'),
        providerModelFixture('glm-4.6', ''),
        providerModelFixture('  ', '  '),
      ],
    },
    {
      id: 'plugin-error',
      listError: 'network failed',
      models: [providerModelFixture('claude-4')],
    },
    {
      id: 'plugin-empty',
      listError: '',
      models: [],
    },
  ]);

  assert.deepEqual([...map.keys()], ['plugin-ready']);
  assert.deepEqual(
    [...(map.get('plugin-ready') ?? [])].sort(),
    ['glm-4.6', 'gpt-5', 'gpt-5-upstream'],
  );
  assert.equal(map.has('plugin-error'), false);
  assert.equal(map.has('plugin-empty'), false);
});

const modelAwareAvailabilityFixture = (): ModelRouteChannelAvailability => ({
  ...channelAvailabilityFixture(),
  providerModelIdsByProvider: new Map([
    ['plugin-ready', new Set(['gpt-5', 'gpt-5-upstream'])],
    ['custom-on', new Set(['deepseek-chat'])],
  ]),
});

test('resolveModelRouteTargetStatus resolves channel status before checking the model', () => {
  const availability = modelAwareAvailabilityFixture();

  assert.equal(
    resolveModelRouteTargetStatus(
      { providerId: 'plugin-ready', targetModel: 'gpt-5' },
      availability,
    ),
    'available',
  );
  assert.equal(
    resolveModelRouteTargetStatus(
      { providerId: 'plugin-ready', targetModel: 'gpt-5-upstream' },
      availability,
    ),
    'available',
  );
  assert.equal(
    resolveModelRouteTargetStatus(
      { providerId: 'custom-on', targetModel: 'deepseek-chat' },
      availability,
    ),
    'available',
  );
  assert.equal(
    resolveModelRouteTargetStatus(
      { providerId: 'plugin-ready', targetModel: 'removed-model' },
      availability,
    ),
    'model_missing',
  );
  assert.equal(
    resolveModelRouteTargetStatus(
      { providerId: 'custom-on', targetModel: 'removed-model' },
      availability,
    ),
    'model_missing',
  );
  assert.equal(
    resolveModelRouteTargetStatus(
      { providerId: 'custom-off', targetModel: 'removed-model' },
      availability,
    ),
    'channel_disabled',
  );
  assert.equal(
    resolveModelRouteTargetStatus(
      { providerId: 'plugin-gone', targetModel: 'gpt-5' },
      availability,
    ),
    'missing',
  );
  assert.equal(
    resolveModelRouteTargetStatus(
      { providerId: 'plugin-no-accounts', targetModel: 'gpt-5' },
      availability,
    ),
    'no_enabled_accounts',
  );
});

test('resolveModelRouteTargetStatus is conservative without a model id or provider index', () => {
  const availability = modelAwareAvailabilityFixture();

  assert.equal(
    resolveModelRouteTargetStatus({ providerId: 'plugin-ready', targetModel: '   ' }, availability),
    'available',
  );
  assert.equal(
    resolveModelRouteTargetStatus({ providerId: 'plugin-ready' }, availability),
    'available',
  );
  assert.equal(
    resolveModelRouteTargetStatus(
      { providerId: 'plugin-ready', targetModel: 'removed-model' },
      channelAvailabilityFixture(),
    ),
    'available',
  );
  // A provider omitted from the index (load error / empty custom channel) must
  // not flag its rules as model_missing.
  assert.equal(
    resolveModelRouteTargetStatus(
      { providerId: 'plugin-ready', targetModel: 'removed-model' },
      { ...availability, providerModelIdsByProvider: new Map() },
    ),
    'available',
  );
});

test('countRouteChannelAvailability marks channels with only removed-model rules unavailable', () => {
  const availability = modelAwareAvailabilityFixture();

  assert.deepEqual(
    countRouteChannelAvailability(
      [
        { providerId: 'plugin-ready', targetModel: 'gpt-5', enabled: true },
        { providerId: 'plugin-ready', targetModel: 'removed-model', enabled: true },
        { providerId: 'custom-on', targetModel: 'removed-model', enabled: true },
      ],
      availability,
    ),
    { availableCount: 1, unavailableChannelCount: 1 },
  );
  // An available rule later on the same channel still wins regardless of order.
  assert.deepEqual(
    countRouteChannelAvailability(
      [
        { providerId: 'plugin-ready', targetModel: 'removed-model', enabled: true },
        { providerId: 'plugin-ready', targetModel: 'gpt-5', enabled: true },
      ],
      availability,
    ),
    { availableCount: 1, unavailableChannelCount: 0 },
  );
  // Disabled rules with removed models are ignored entirely.
  assert.deepEqual(
    countRouteChannelAvailability(
      [{ providerId: 'plugin-ready', targetModel: 'removed-model', enabled: false }],
      availability,
    ),
    { availableCount: 0, unavailableChannelCount: 0 },
  );
});

test('computePriorityWeightPreview excludes inactive channels from the weight share', () => {
  const targets = [
    { id: 'active-heavy', priority: 0, weight: 300, enabled: true, providerId: 'a' },
    { id: 'active-light', priority: 0, weight: 100, enabled: true, providerId: 'a' },
    { id: 'channel-down', priority: 0, weight: 600, enabled: true, providerId: 'b' },
    { id: 'rule-off', priority: 0, weight: 800, enabled: false, providerId: 'a' },
  ];
  const isActive = (target: (typeof targets)[number]) => target.providerId === 'a';

  const groups = computePriorityWeightPreview(targets, isActive);

  assert.equal(groups[0].totalEnabledWeight, 400);
  assert.deepEqual(
    groups[0].entries.map((entry) => [entry.target.id, entry.percent]),
    [
      ['active-heavy', 75],
      ['active-light', 25],
      ['channel-down', null],
      ['rule-off', null],
    ],
  );

  const allInactive = computePriorityWeightPreview(targets, () => false);
  assert.equal(allInactive[0].totalEnabledWeight, 0);
  assert.deepEqual(
    allInactive[0].entries.map((entry) => entry.percent),
    [null, null, null, null],
  );
});

test('computePriorityWeightPreview excludes rules whose upstream model is missing', () => {
  const availability = modelAwareAvailabilityFixture();
  const targets = [
    {
      id: 'valid',
      priority: 0,
      weight: 100,
      enabled: true,
      providerId: 'plugin-ready',
      targetModel: 'gpt-5',
    },
    {
      id: 'missing',
      priority: 0,
      weight: 300,
      enabled: true,
      providerId: 'plugin-ready',
      targetModel: 'removed-model',
    },
    {
      id: 'other-channel-missing',
      priority: 0,
      weight: 100,
      enabled: true,
      providerId: 'custom-on',
      targetModel: 'removed-model',
    },
  ];

  const groups = computePriorityWeightPreview(
    targets,
    (target) => resolveModelRouteTargetStatus(target, availability) === 'available',
  );

  assert.equal(groups[0].totalEnabledWeight, 100);
  assert.deepEqual(
    groups[0].entries.map((entry) => [entry.target.id, entry.percent]),
    [
      ['valid', 100],
      ['missing', null],
      ['other-channel-missing', null],
    ],
  );
});

const presetFixture = (patch: {
  id: string;
  name?: string;
  contextLimit?: number;
  outputLimit?: number;
  attachment?: boolean;
  reasoning?: boolean;
  tool_call?: boolean;
  temperature?: boolean;
  modalities?: { input: string[]; output: string[] };
  variants?: Record<string, { disabled?: boolean }>;
}) => ({
  id: patch.id,
  name: patch.name ?? patch.id,
  contextLimit: patch.contextLimit,
  outputLimit: patch.outputLimit,
  attachment: patch.attachment,
  reasoning: patch.reasoning,
  tool_call: patch.tool_call,
  temperature: patch.temperature,
  modalities: patch.modalities,
  variants: patch.variants,
});

test('collectPresetModelsForDeveloper flattens, filters and dedupes in JSON order', () => {
  const presetMap = {
    '@ai-sdk/anthropic': [
      presetFixture({ id: 'claude-test', name: 'Claude Test' }),
      presetFixture({ id: 'gpt-duplicate', name: 'GPT Duplicate' }),
    ],
    '@ai-sdk/openai': [
      presetFixture({ id: 'gpt-test', name: 'GPT Test' }),
      presetFixture({ id: 'gpt-duplicate', name: 'GPT Duplicate Again' }),
    ],
    '@ai-sdk/xai': [
      // ID inference says `other`; the npm hint assigns it to xAI.
      presetFixture({ id: 'sonic-1', name: 'Sonic 1' }),
    ],
    '@ai-sdk/openai-compatible': [
      presetFixture({ id: 'dfmodel', name: 'DF Model' }),
    ],
  };

  assert.deepEqual(
    collectPresetModelsForDeveloper(presetMap).map((preset) => preset.id),
    ['claude-test', 'gpt-duplicate', 'gpt-test', 'sonic-1', 'dfmodel'],
  );
  assert.deepEqual(
    collectPresetModelsForDeveloper(presetMap, 'anthropic').map((preset) => preset.id),
    ['claude-test'],
  );
  assert.deepEqual(
    collectPresetModelsForDeveloper(presetMap, 'openai').map((preset) => preset.id),
    ['gpt-duplicate', 'gpt-test'],
  );
  assert.deepEqual(
    collectPresetModelsForDeveloper(presetMap, 'xai').map((preset) => preset.id),
    ['sonic-1'],
  );
  assert.deepEqual(
    collectPresetModelsForDeveloper(presetMap, 'other').map((preset) => preset.id),
    ['dfmodel'],
  );
  // Custom developers list every preset.
  assert.equal(collectPresetModelsForDeveloper(presetMap, 'my-vendor').length, 5);
});

test('collectModelRoutePresets merges L1, curated non-chat and L2 presets with precedence', () => {
  const presetMap = {
    '@ai-sdk/openai': [
      presetFixture({ id: 'gpt-test', name: 'GPT Test' }),
      presetFixture({
        id: 'gemini-2.5-flash-image',
        name: 'L1 Gemini Image',
        modalities: { input: ['text'], output: ['text', 'image'] },
      }),
      presetFixture({ id: 'text-embedding-3-small', name: 'L1 Dup Embedding' }),
    ],
    '@ai-sdk/anthropic': [presetFixture({ id: 'claude-test', name: 'Claude Test' })],
  };
  const catalogModels = [
    {
      id: 'gpt-test',
      name: 'Catalog GPT Duplicate',
      npm: '@ai-sdk/openai',
      providerId: 'openai',
    },
    {
      id: 'catalog-embed',
      name: 'Catalog Embed',
      npm: '@ai-sdk/openai',
      providerId: 'cohere',
    },
    {
      id: 'gpt-image-catalog',
      name: 'Catalog Image',
      npm: '@ai-sdk/openai',
      providerId: 'openai',
      modalities: { input: ['text'], output: ['image'] },
    },
    {
      id: 'some-video-x',
      name: 'Catalog Video',
      npm: '@ai-sdk/openai-compatible',
      providerId: 'tencent',
      modalities: { input: ['text'], output: ['video'] },
    },
  ];

  const all = collectModelRoutePresets(presetMap, { catalogModels });
  const allIds = all.map((preset) => preset.id);
  assert.deepEqual(
    allIds.slice(0, 4),
    ['gpt-test', 'gemini-2.5-flash-image', 'text-embedding-3-small', 'claude-test'],
  );
  assert.equal(
    new Set(allIds.map((id) => id.toLowerCase())).size,
    allIds.length,
    'merged presets must be globally unique',
  );

  // Shared IDs keep one entry with curated non-chat metadata.
  assert.equal(allIds.filter((id) => id === 'gemini-2.5-flash-image').length, 1);
  const geminiImage = all.find((preset) => preset.id === 'gemini-2.5-flash-image');
  assert.equal(geminiImage?.modelType, 'image');
  assert.equal(geminiImage?.developer, 'google');
  assert.equal(geminiImage?.name, 'Gemini 2.5 Flash Image');
  assert.equal(geminiImage?.contextLimit, 32768);
  assert.equal(allIds.filter((id) => id === 'text-embedding-3-small').length, 1);
  const embedding = all.find((preset) => preset.id === 'text-embedding-3-small');
  assert.equal(embedding?.modelType, 'embedding');
  assert.equal(embedding?.developer, 'openai');
  assert.equal(embedding?.contextLimit, 8191);

  // L1 precedes curated non-chat presets, which precede L2 catalog entries.
  assert.ok(allIds.indexOf('claude-test') < allIds.indexOf('text-embedding-3-large'));
  const lastCuratedIndex = allIds.indexOf('system-one');
  assert.ok(lastCuratedIndex < allIds.indexOf('catalog-embed'));
  assert.ok(allIds.indexOf('catalog-embed') < allIds.indexOf('gpt-image-catalog'));
  assert.ok(allIds.indexOf('gpt-image-catalog') < allIds.indexOf('some-video-x'));

  // L1 wins over a same-ID catalog entry.
  assert.equal(allIds.filter((id) => id === 'gpt-test').length, 1);
  const gptTest = all.find((preset) => preset.id === 'gpt-test');
  assert.equal(gptTest?.name, 'GPT Test');
  assert.equal(gptTest?.modelType, 'chat');

  // L2 generic IDs use providerId mapping; output modality infers the type.
  const catalogEmbed = all.find((preset) => preset.id === 'catalog-embed');
  assert.equal(catalogEmbed?.developer, 'cohere');
  assert.equal(catalogEmbed?.modelType, 'embedding');
  const catalogVideo = all.find((preset) => preset.id === 'some-video-x');
  assert.equal(catalogVideo?.developer, 'tencent');
  assert.equal(catalogVideo?.modelType, 'video');
});

test('collectModelRoutePresets filters by developer and non-chat model type', () => {
  const presetMap = {
    '@ai-sdk/openai': [
      presetFixture({ id: 'gpt-test', name: 'GPT Test' }),
      presetFixture({ id: 'gemini-2.5-flash-image', name: 'L1 Gemini Image' }),
    ],
  };
  const catalogModels = [
    {
      id: 'gpt-image-catalog',
      name: 'Catalog Image',
      npm: '@ai-sdk/openai',
      providerId: 'openai',
      modalities: { input: ['text'], output: ['image'] },
    },
  ];

  const openaiImages = collectModelRoutePresets(presetMap, {
    developer: 'openai',
    modelType: 'image',
    catalogModels,
  });
  assert.ok(openaiImages.length > 0);
  assert.ok(openaiImages.every((preset) =>
    preset.developer === 'openai' && preset.modelType === 'image'));
  const openaiImageIds = openaiImages.map((preset) => preset.id);
  assert.ok(openaiImageIds.includes('dall-e-3'));
  assert.ok(openaiImageIds.includes('gpt-image-2'));
  assert.ok(openaiImageIds.includes('gpt-image-catalog'));
  assert.equal(openaiImageIds.includes('gemini-2.5-flash-image'), false);
  assert.equal(openaiImageIds.includes('sora-2'), false);
  assert.equal(openaiImageIds.includes('gpt-test'), false);

  // A missing type and an explicit `chat` both show every kind for the vendor.
  const openaiAll = collectModelRoutePresets(presetMap, {
    developer: 'openai',
    catalogModels,
  });
  const openaiChat = collectModelRoutePresets(presetMap, {
    developer: 'openai',
    modelType: 'chat',
    catalogModels,
  });
  const openaiAllIds = openaiAll.map((preset) => preset.id);
  assert.deepEqual(openaiChat.map((preset) => preset.id), openaiAllIds);
  assert.ok(openaiAllIds.includes('gpt-test'));
  assert.ok(openaiAllIds.includes('text-embedding-3-small'));
  assert.ok(openaiAllIds.includes('dall-e-3'));
  assert.ok(openaiAllIds.includes('sora-2'));
  assert.ok(openaiAllIds.indexOf('gpt-test') < openaiAllIds.indexOf('dall-e-3'));
  assert.ok(openaiAll.every((preset) => preset.developer === 'openai'));

  // Custom or empty developers do not filter by vendor.
  const customImages = collectModelRoutePresets(presetMap, {
    developer: 'my-vendor',
    modelType: 'image',
    catalogModels,
  });
  assert.ok(customImages.some((preset) => preset.id === 'gemini-2.5-flash-image'));
  assert.ok(customImages.some((preset) => preset.id === 'dall-e-3'));
  const unfiltered = collectModelRoutePresets(presetMap, { catalogModels });
  assert.equal(
    collectModelRoutePresets(presetMap, { developer: 'my-vendor', catalogModels }).length,
    unfiltered.length,
  );
  assert.ok(unfiltered.length > openaiAll.length);

  // `decider` answers decisions via compatibleModelTypes.
  assert.deepEqual(
    collectModelRoutePresets(presetMap, { modelType: 'decisions' }).map((preset) => preset.id),
    ['decider'],
  );
  assert.deepEqual(
    collectModelRoutePresets(presetMap, { modelType: 'systemone' }).map((preset) => preset.id),
    ['decider', 'system-one'],
  );
  assert.ok(
    collectModelRoutePresets(presetMap, { modelType: 'video' })
      .every((preset) => preset.modelType === 'video'),
  );
  assert.ok(
    collectModelRoutePresets(presetMap, { modelType: 'audio' })
      .every((preset) => preset.modelType === 'audio'),
  );
  assert.ok(
    collectModelRoutePresets(presetMap, { modelType: 'rerank' })
      .every((preset) => preset.modelType === 'rerank'),
  );
  assert.ok(
    collectModelRoutePresets(presetMap, { modelType: 'embedding' })
      .every((preset) => preset.modelType === 'embedding'),
  );
});

test('shared non-chat preset IDs do not inherit L1 chat capabilities', () => {
  const presetMap = {
    '@ai-sdk/google': [
      presetFixture({
        id: 'gemini-2.5-flash-image',
        name: 'L1 Gemini Image',
        reasoning: true,
        tool_call: true,
        attachment: true,
        modalities: { input: ['text', 'image'], output: ['text', 'image'] },
      }),
    ],
  };

  const collected = collectModelRoutePresets(presetMap);
  const collectedPreset = collected.find((preset) => preset.id === 'gemini-2.5-flash-image');
  assert.ok(collectedPreset);
  const collectedFields = presetModelToRouteFields(collectedPreset);
  assert.equal(collectedFields.modelType, 'image');
  assert.equal(collectedFields.modelCard.reasoning, false);
  assert.equal(collectedFields.modelCard.toolCall, false);
  assert.deepEqual(collectedFields.modelCard.outputModalities, ['image']);

  const found = findModelRoutePresetById('gemini-2.5-flash-image', presetMap);
  assert.ok(found);
  const foundFields = presetModelToRouteFields(found);
  assert.equal(foundFields.modelType, 'image');
  assert.equal(foundFields.modelCard.reasoning, false);
  assert.equal(foundFields.modelCard.toolCall, false);
});

test('findModelRoutePresetById looks up curated non-chat, L1 and L2 presets case-insensitively', () => {
  const presetMap = {
    '@ai-sdk/openai': [
      presetFixture({ id: 'gpt-test', name: 'GPT Test' }),
      presetFixture({ id: 'gemini-2.5-flash-image', name: 'L1 Gemini Image' }),
    ],
    '@ai-sdk/anthropic': [presetFixture({ id: 'claude-test', name: 'Claude Test' })],
  };
  const catalogModels = [
    {
      id: 'gpt-test',
      name: 'Catalog GPT Duplicate',
      npm: '@ai-sdk/openai',
      providerId: 'openai',
    },
    {
      id: 'catalog-embed',
      name: 'Catalog Embed',
      npm: '@ai-sdk/openai',
      providerId: 'cohere',
    },
    {
      id: 'some-video-x',
      name: 'Catalog Video',
      npm: '@ai-sdk/openai-compatible',
      providerId: 'tencent',
      modalities: { input: ['text'], output: ['video'] },
    },
  ];

  const dallE = findModelRoutePresetById('  DALL-E-3 ', presetMap, catalogModels);
  assert.equal(dallE?.id, 'dall-e-3');
  assert.equal(dallE?.developer, 'openai');
  assert.equal(dallE?.modelType, 'image');
  assert.deepEqual(dallE?.modalities?.output, ['image']);

  const decider = findModelRoutePresetById('DECIDER', presetMap, catalogModels);
  assert.equal(decider?.modelType, 'systemone');
  assert.deepEqual(decider?.compatibleModelTypes, ['decisions']);
  assert.deepEqual(
    (decider as { protocols?: readonly string[] } | undefined)?.protocols,
    ['typesafe-systemone', 'openai-decisions'],
  );
  assert.equal(decider?.developer, 'other');

  const geminiImage = findModelRoutePresetById(
    'gemini-2.5-flash-image',
    presetMap,
    catalogModels,
  );
  assert.equal(geminiImage?.modelType, 'image');
  assert.equal(geminiImage?.developer, 'google');
  assert.equal(geminiImage?.name, 'Gemini 2.5 Flash Image');
  assert.equal(geminiImage?.contextLimit, 32768);

  const claude = findModelRoutePresetById('claude-test', presetMap, catalogModels);
  assert.equal(claude?.modelType, 'chat');
  assert.equal(claude?.developer, 'anthropic');

  // L1 wins over a same-ID L2 catalog entry.
  const gpt = findModelRoutePresetById('gpt-test', presetMap, catalogModels);
  assert.equal(gpt?.name, 'GPT Test');
  assert.equal(gpt?.modelType, 'chat');

  const catalogEmbed = findModelRoutePresetById('catalog-embed', presetMap, catalogModels);
  assert.equal(catalogEmbed?.developer, 'cohere');
  assert.equal(catalogEmbed?.modelType, 'embedding');
  const catalogVideo = findModelRoutePresetById('some-video-x', presetMap, catalogModels);
  assert.equal(catalogVideo?.developer, 'tencent');
  assert.equal(catalogVideo?.modelType, 'video');

  assert.equal(findModelRoutePresetById('missing-model', presetMap, catalogModels), undefined);
  assert.equal(findModelRoutePresetById('   ', presetMap, catalogModels), undefined);
});

test('presetModelToRouteFields maps limits, capabilities and modalities', () => {
  const fields = presetModelToRouteFields(presetFixture({
    id: 'gpt-test',
    name: 'GPT Test',
    contextLimit: 200_000,
    outputLimit: 64_000,
    attachment: true,
    reasoning: true,
    tool_call: true,
    temperature: false,
    modalities: { input: ['text', 'image', 'pdf'], output: ['text'] },
  }));

  assert.equal(fields.modelId, 'gpt-test');
  assert.equal(fields.displayName, 'GPT Test');
  assert.equal(fields.developer, 'openai');
  assert.equal(fields.modelType, 'chat');
  assert.equal(fields.modelCard.contextLimit, 200_000);
  assert.equal(fields.modelCard.maxOutputTokens, 64_000);
  assert.equal(fields.modelCard.toolCall, true);
  assert.equal(fields.modelCard.vision, true);
  assert.equal(fields.modelCard.reasoning, true);
  assert.equal(fields.modelCard.temperature, false);
  assert.deepEqual(fields.modelCard.inputModalities, ['text', 'image', 'pdf']);
  assert.deepEqual(fields.modelCard.outputModalities, ['text']);
});

test('presetModelToRouteFields marks image-only output and falls back for unknown ids', () => {
  const imageFields = presetModelToRouteFields(presetFixture({
    id: 'image-x',
    name: '',
    modalities: { input: ['text'], output: ['image'] },
  }));
  assert.equal(imageFields.displayName, 'image-x');
  assert.equal(imageFields.modelType, 'image');
  assert.equal(imageFields.developer, 'other');

  const fallbackFields = presetModelToRouteFields(
    presetFixture({ id: 'unknown-x', name: 'Unknown' }),
    'my-vendor',
  );
  assert.equal(fallbackFields.developer, 'my-vendor');
});

test('presetModelToRouteFields maps every non-chat model kind', () => {
  const getPreset = (id: string) => {
    const preset = NON_CHAT_PRESET_MODELS.find((item) => item.id === id);
    assert.ok(preset, `missing non-chat preset ${id}`);
    return preset;
  };

  const embeddingFields = presetModelToRouteFields(getPreset('text-embedding-3-large'));
  assert.equal(embeddingFields.modelType, 'embedding');
  assert.equal(embeddingFields.developer, 'openai');
  assert.deepEqual(embeddingFields.modelCard.inputModalities, ['text']);
  assert.deepEqual(embeddingFields.modelCard.outputModalities, ['text']);
  assert.equal(embeddingFields.modelCard.contextLimit, 8191);
  assert.equal(embeddingFields.modelCard.temperature, false);
  assert.equal(embeddingFields.modelCard.toolCall, false);
  assert.equal(embeddingFields.modelCard.vision, false);

  const rerankFields = presetModelToRouteFields(getPreset('rerank-2.5'));
  assert.equal(rerankFields.modelType, 'rerank');
  assert.equal(rerankFields.developer, 'voyage');
  assert.deepEqual(rerankFields.modelCard.outputModalities, ['text']);
  assert.equal(rerankFields.modelCard.temperature, false);

  const imageFields = presetModelToRouteFields(getPreset('gpt-image-2'));
  assert.equal(imageFields.modelType, 'image');
  assert.equal(imageFields.developer, 'openai');
  assert.deepEqual(imageFields.modelCard.inputModalities, ['text', 'image']);
  assert.deepEqual(imageFields.modelCard.outputModalities, ['image']);
  assert.equal(imageFields.modelCard.vision, true);
  assert.equal(imageFields.modelCard.temperature, false);
  assert.equal(imageFields.modelCard.contextLimit, 8192);

  const geminiImageFields = presetModelToRouteFields(getPreset('gemini-2.5-flash-image'));
  assert.equal(geminiImageFields.modelType, 'image');
  assert.equal(geminiImageFields.developer, 'google');
  assert.equal(geminiImageFields.modelCard.temperature, true);
  assert.equal(geminiImageFields.modelCard.vision, true);
  assert.deepEqual(geminiImageFields.modelCard.outputModalities, ['image']);

  const videoFields = presetModelToRouteFields(getPreset('sora-2'));
  assert.equal(videoFields.modelType, 'video');
  assert.equal(videoFields.developer, 'openai');
  assert.deepEqual(videoFields.modelCard.inputModalities, ['text', 'image']);
  assert.deepEqual(videoFields.modelCard.outputModalities, ['video']);
  assert.equal(videoFields.modelCard.vision, true);
  assert.equal(videoFields.modelCard.temperature, false);

  const ttsFields = presetModelToRouteFields(getPreset('gpt-4o-mini-tts'));
  assert.equal(ttsFields.modelType, 'audio');
  assert.equal(ttsFields.developer, 'openai');
  assert.deepEqual(ttsFields.modelCard.inputModalities, ['text']);
  assert.deepEqual(ttsFields.modelCard.outputModalities, ['audio']);
  assert.equal(ttsFields.modelCard.vision, false);
  assert.equal(ttsFields.modelCard.temperature, false);

  const asrFields = presetModelToRouteFields(getPreset('whisper-1'));
  assert.equal(asrFields.modelType, 'audio');
  assert.deepEqual(asrFields.modelCard.inputModalities, ['audio']);
  assert.deepEqual(asrFields.modelCard.outputModalities, ['text']);
  assert.equal(asrFields.modelCard.temperature, false);

  const realtimeFields = presetModelToRouteFields(getPreset('gpt-realtime-2.1'));
  assert.equal(realtimeFields.modelType, 'audio');
  assert.equal(realtimeFields.modelCard.contextLimit, 128000);
  assert.equal(realtimeFields.modelCard.maxOutputTokens, 32000);
  assert.deepEqual(realtimeFields.modelCard.inputModalities, ['text', 'audio', 'image']);
  assert.deepEqual(realtimeFields.modelCard.outputModalities, ['text', 'audio']);
  assert.equal(realtimeFields.modelCard.vision, true);

  const systemOneFields = presetModelToRouteFields(getPreset('decider'));
  assert.equal(systemOneFields.modelType, 'systemone');
  assert.equal(systemOneFields.developer, 'other');
  assert.equal(systemOneFields.modelCard.temperature, false);
  assert.equal(
    presetModelToRouteFields(getPreset('decider'), undefined, 'decisions').modelType,
    'decisions',
  );
  assert.equal(
    presetModelToRouteFields(getPreset('decider'), undefined, 'chat').modelType,
    'systemone',
  );

  const decisionsPreset = {
    id: 'decision-probe',
    name: 'Decision Probe',
    developer: 'other',
    modelType: 'decisions',
    modalities: { input: ['text'], output: ['text'] },
  };
  const decisionsFields = presetModelToRouteFields(decisionsPreset);
  assert.equal(decisionsFields.modelType, 'decisions');
  assert.equal(decisionsFields.developer, 'other');
  assert.equal(decisionsFields.modelCard.temperature, false);

  // Explicit `other` falls back to a custom vendor, and chat temperature keeps
  // its historical default-on contract.
  assert.equal(presetModelToRouteFields(getPreset('bge-m3')).developer, 'other');
  assert.equal(
    presetModelToRouteFields(getPreset('bge-m3'), 'my-vendor').developer,
    'my-vendor',
  );
  const chatDefaultFields = presetModelToRouteFields(presetFixture({ id: 'gpt-test' }));
  assert.equal(chatDefaultFields.modelType, 'chat');
  assert.equal(chatDefaultFields.modelCard.temperature, true);
});

test('normalizeModelRouteCard fills defaults and derives vision from image input', () => {
  assert.deepEqual(normalizeModelRouteCard(null), DEFAULT_MODEL_ROUTE_CARD);

  const card = normalizeModelRouteCard({
    vision: true,
    inputModalities: ['text'],
    outputModalities: [],
    temperature: false,
  });
  // A stored vision flag survives without inventing an image input modality.
  assert.deepEqual(card.inputModalities, ['text']);
  assert.equal(card.vision, true);
  assert.deepEqual(card.outputModalities, ['text']);
  assert.equal(card.temperature, false);
  assert.equal(card.contextLimit, null);

  const imageOnly = normalizeModelRouteCard({ inputModalities: ['image'] });
  assert.equal(imageOnly.vision, true);
  assert.deepEqual(imageOnly.inputModalities, ['image']);
});

test('presetModelToRouteFields keeps attachment-only vision without adding image input', () => {
  const fields = presetModelToRouteFields(presetFixture({
    id: 'deepseek-chat',
    attachment: true,
    modalities: { input: ['text'], output: ['text'] },
  }));
  assert.equal(fields.modelCard.vision, true);
  assert.deepEqual(fields.modelCard.inputModalities, ['text']);
});

test('collectPresetReasoningEfforts keeps enabled variant keys in canonical order', () => {
  assert.deepEqual(MODEL_ROUTE_REASONING_EFFORTS, [
    'none',
    'minimal',
    'low',
    'medium',
    'high',
    'xhigh',
    'max',
  ]);
  assert.deepEqual(
    collectPresetReasoningEfforts({
      max: {},
      HIGH: {},
      low: {},
      medium: { disabled: true },
      xhigh: { disabled: true },
      fast: {},
    }),
    ['low', 'high', 'max'],
  );
  assert.deepEqual(collectPresetReasoningEfforts({}), []);
  assert.deepEqual(collectPresetReasoningEfforts(undefined), []);
});

test('presetModelToRouteFields maps preset variants onto reasoning efforts', () => {
  const fields = presetModelToRouteFields(presetFixture({
    id: 'reasoning-test',
    reasoning: true,
    variants: {
      low: {},
      medium: {},
      high: {},
      max: { disabled: true },
    },
  }));

  assert.equal(fields.modelCard.reasoning, true);
  assert.deepEqual(fields.modelCard.reasoningEfforts, ['low', 'medium', 'high']);
});

test('normalizeModelRouteCard filters, dedupes and orders reasoning efforts', () => {
  assert.deepEqual(DEFAULT_MODEL_ROUTE_CARD.reasoningEfforts, []);
  assert.deepEqual(normalizeModelRouteCard({ reasoningEfforts: [] }).reasoningEfforts, []);
  assert.deepEqual(
    normalizeModelRouteCard({
      reasoningEfforts: ['MAX', 'low', 'LOW', 'medium', 'bogus', ' high '],
    }).reasoningEfforts,
    ['low', 'medium', 'high', 'max'],
  );
  assert.deepEqual(
    normalizeModelRouteCard({ reasoningEfforts: ['bogus'] }).reasoningEfforts,
    [],
  );
});

test('model cards no longer carry route-local pricing', () => {
  assert.equal('cost' in DEFAULT_MODEL_ROUTE_CARD, false);
  assert.equal('cost' in normalizeModelRouteCard(null), false);
  const fields = presetModelToRouteFields(presetFixture({ id: 'gpt-test' }));
  assert.equal('cost' in fields.modelCard, false);
});

test('normalizePricingDraftValue keeps finite non-negative prices and drops the rest', () => {
  assert.equal(normalizePricingDraftValue(1.25), 1.25);
  assert.equal(normalizePricingDraftValue(0), 0);
  assert.equal(normalizePricingDraftValue(-0), 0);
  assert.equal(normalizePricingDraftValue(-1), null);
  assert.equal(normalizePricingDraftValue(Number.NaN), null);
  assert.equal(normalizePricingDraftValue(Infinity), null);
  assert.equal(normalizePricingDraftValue(null), null);
  assert.equal(normalizePricingDraftValue(undefined), null);
});

test('pricingDraftFromResolved fills the draft and keeps zero prices', () => {
  assert.deepEqual(pricingDraftFromResolved(null), EMPTY_MODEL_ROUTE_PRICING_DRAFT);
  assert.deepEqual(
    pricingDraftFromResolved({
      matchedModelId: 'gpt-test',
      matchKind: 'exact',
      input: 1.5,
      output: 0,
      cacheRead: 0.15,
      cacheWrite: -1,
    }),
    { input: 1.5, output: 0, cacheRead: 0.15, cacheWrite: null },
  );
});

test('isPricingDraftEmpty only treats four blank prices as empty', () => {
  assert.equal(isPricingDraftEmpty(EMPTY_MODEL_ROUTE_PRICING_DRAFT), true);
  assert.equal(
    isPricingDraftEmpty({ input: 0, output: null, cacheRead: null, cacheWrite: null }),
    false,
  );
  assert.equal(
    isPricingDraftEmpty({ input: null, output: null, cacheRead: null, cacheWrite: 0 }),
    false,
  );
});

test('pricingDraftsEqual compares every price field', () => {
  const draft = { input: 1, output: 2, cacheRead: 0, cacheWrite: null };
  assert.equal(pricingDraftsEqual(draft, { ...draft }), true);
  assert.equal(pricingDraftsEqual(draft, { ...draft, output: 3 }), false);
  assert.equal(
    pricingDraftsEqual(EMPTY_MODEL_ROUTE_PRICING_DRAFT, { ...EMPTY_MODEL_ROUTE_PRICING_DRAFT }),
    true,
  );
});

test('formatPricingDecimal writes plain decimals without scientific notation', () => {
  assert.equal(formatPricingDecimal(null), '0');
  assert.equal(formatPricingDecimal(0), '0');
  assert.equal(formatPricingDecimal(2.5), '2.5');
  assert.equal(formatPricingDecimal(2), '2');
  assert.equal(formatPricingDecimal(0.1), '0.1');
  assert.equal(formatPricingDecimal(1e-7), '0.0000001');
  assert.equal(formatPricingDecimal(1.5e-7), '0.00000015');
  assert.equal(formatPricingDecimal(1e21), '1000000000000000000000');
  assert.equal(formatPricingDecimal(-1), '0');
});

test('buildGlobalPricingUpsert pads blank prices and falls back to the model ID', () => {
  assert.deepEqual(
    buildGlobalPricingUpsert(' gpt-5 ', '  ', {
      input: 1.5,
      output: 0,
      cacheRead: null,
      cacheWrite: 1e-7,
    }),
    {
      model_id: 'gpt-5',
      display_name: 'gpt-5',
      input_cost_per_million: '1.5',
      output_cost_per_million: '0',
      cache_read_cost_per_million: '0',
      cache_creation_cost_per_million: '0.0000001',
    },
  );
  assert.equal(
    buildGlobalPricingUpsert('gpt-5', ' GPT Five ', EMPTY_MODEL_ROUTE_PRICING_DRAFT).display_name,
    'GPT Five',
  );
});

const exactResolvedPricing = {
  matchedModelId: 'gpt-5',
  matchKind: 'exact' as const,
  input: 1,
  output: 2,
  cacheRead: 0,
  cacheWrite: 0,
};

const fallbackResolvedPricing = {
  matchedModelId: 'gpt-5-mini',
  matchKind: 'fallback' as const,
  input: 0.5,
  output: 1,
  cacheRead: 0,
  cacheWrite: 0,
};

test('decideGlobalPricingMutation ignores clean or unchanged drafts', () => {
  const draft = { input: 1, output: 2, cacheRead: 0, cacheWrite: null };
  assert.deepEqual(
    decideGlobalPricingMutation('gpt-5', 'GPT Five', draft, draft, exactResolvedPricing, false),
    { kind: 'noop' },
  );
  assert.deepEqual(
    decideGlobalPricingMutation('gpt-5', 'GPT Five', draft, { ...draft }, exactResolvedPricing, true),
    { kind: 'noop' },
  );
});

test('decideGlobalPricingMutation upserts any non-blank dirty draft', () => {
  assert.deepEqual(
    decideGlobalPricingMutation(
      'gpt-5',
      'GPT Five',
      { input: 1, output: 2, cacheRead: null, cacheWrite: null },
      EMPTY_MODEL_ROUTE_PRICING_DRAFT,
      null,
      true,
    ),
    {
      kind: 'upsert',
      pricing: {
        model_id: 'gpt-5',
        display_name: 'GPT Five',
        input_cost_per_million: '1',
        output_cost_per_million: '2',
        cache_read_cost_per_million: '0',
        cache_creation_cost_per_million: '0',
      },
    },
  );
});

test('decideGlobalPricingMutation reuses the matched exact row id when casing differs', () => {
  const caseDifferentExact = {
    matchedModelId: 'GPT-5',
    matchKind: 'exact' as const,
    input: 1,
    output: 2,
    cacheRead: 0,
    cacheWrite: 0,
  };
  assert.deepEqual(
    decideGlobalPricingMutation(
      'gpt-5',
      'GPT Five',
      { input: 3, output: 4, cacheRead: null, cacheWrite: null },
      { input: 1, output: 2, cacheRead: 0, cacheWrite: 0 },
      caseDifferentExact,
      true,
    ),
    {
      kind: 'upsert',
      pricing: {
        model_id: 'GPT-5',
        display_name: 'GPT Five',
        input_cost_per_million: '3',
        output_cost_per_million: '4',
        cache_read_cost_per_million: '0',
        cache_creation_cost_per_million: '0',
      },
    },
  );
});

test('decideGlobalPricingMutation deletes only an exact row cleared to blank', () => {
  assert.deepEqual(
    decideGlobalPricingMutation(
      'gpt-5',
      'GPT Five',
      { ...EMPTY_MODEL_ROUTE_PRICING_DRAFT },
      { input: 1, output: 2, cacheRead: 0, cacheWrite: 0 },
      exactResolvedPricing,
      true,
    ),
    { kind: 'delete', modelId: 'gpt-5' },
  );
  // Clearing an inherited fallback must never delete the other model's row.
  assert.deepEqual(
    decideGlobalPricingMutation(
      'gpt-5',
      'GPT Five',
      { ...EMPTY_MODEL_ROUTE_PRICING_DRAFT },
      { input: 0.5, output: 1, cacheRead: 0, cacheWrite: 0 },
      fallbackResolvedPricing,
      true,
    ),
    { kind: 'noop' },
  );
  assert.deepEqual(
    decideGlobalPricingMutation(
      'gpt-5',
      'GPT Five',
      { ...EMPTY_MODEL_ROUTE_PRICING_DRAFT },
      EMPTY_MODEL_ROUTE_PRICING_DRAFT,
      null,
      true,
    ),
    { kind: 'noop' },
  );
});

const conditionLabels: Record<string, string> = {
  'plugins.routes.conditions.fields.promptTokens': 'Prompt tokens',
  'plugins.routes.conditions.fields.stream': 'Stream',
  'plugins.routes.conditions.fields.hasImage': 'Has image',
  'plugins.routes.conditions.fields.hasVideo': 'Has video',
  'plugins.routes.conditions.fields.hasDocument': 'Has document',
  'plugins.routes.conditions.fields.hasAudio': 'Has audio',
  'plugins.routes.conditions.fields.requestFormat': 'Request format',
  'plugins.routes.conditions.fields.reasoningEffort': 'Reasoning effort',
  'plugins.routes.conditions.fields.dailyTime': 'Daily time',
  'plugins.routes.conditions.fields.requestHeader': 'Request header',
  'plugins.routes.conditions.operators.lt': '<',
  'plugins.routes.conditions.operators.lte': '<=',
  'plugins.routes.conditions.operators.gt': '>',
  'plugins.routes.conditions.operators.gte': '>=',
  'plugins.routes.conditions.operators.eq': '=',
  'plugins.routes.conditions.operators.ne': '!=',
  'plugins.routes.conditions.operators.within': 'within',
  'plugins.routes.conditions.operators.notWithin': 'not within',
  'plugins.routes.conditions.operators.contains': 'contains',
  'plugins.routes.conditions.operators.notContains': 'does not contain',
  'plugins.routes.conditions.operators.startWith': 'starts with',
  'plugins.routes.conditions.operators.endWith': 'ends with',
  'plugins.routes.conditions.logicAnd': 'AND',
  'plugins.routes.conditions.logicOr': 'OR',
  'plugins.routes.conditions.values.yes': 'Yes',
  'plugins.routes.conditions.values.no': 'No',
};

const conditionT = ((key: string) => conditionLabels[key] ?? key) as unknown as TFunction;

test('condition constants list the gateway request formats and header suggestions', () => {
  assert.deepEqual(
    [...MODEL_ROUTE_REQUEST_FORMATS],
    [
      'openai/chat_completions',
      'openai/responses',
      'openai/responses_compact',
      'anthropic/messages',
      'gemini/contents',
    ],
  );
  assert.deepEqual(
    [...MODEL_ROUTE_CONDITION_FIELD_KEYS],
    [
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
    ],
  );
  assert.ok(MODEL_ROUTE_HEADER_SUGGESTIONS.includes('User-Agent'));
  assert.ok(MODEL_ROUTE_HEADER_SUGGESTIONS.includes('X-Model'));
  assert.ok(MODEL_ROUTE_HEADER_SUGGESTIONS.includes('X-Session-Id'));
  assert.equal(
    MODEL_ROUTE_DAILY_TIME_PATTERN.test('22:00-06:00'),
    true,
  );
  assert.equal(
    MODEL_ROUTE_DAILY_TIME_PATTERN.test('9:00-18:00'),
    false,
  );
});

test('getModelRouteConditionFieldKey recognizes built-ins and request headers', () => {
  assert.equal(getModelRouteConditionFieldKey('prompt_tokens'), 'prompt_tokens');
  assert.equal(getModelRouteConditionFieldKey(' daily_time '), 'daily_time');
  assert.equal(getModelRouteConditionFieldKey('request_header'), 'request_header');
  assert.equal(
    getModelRouteConditionFieldKey('request_header.User-Agent'),
    'request_header',
  );
  assert.equal(getModelRouteConditionFieldKey('future_field'), null);
  assert.equal(getModelRouteConditionFieldKey(''), null);
});

test('getAllowedOperatorsForConditionField matches each field semantics', () => {
  assert.deepEqual(
    getAllowedOperatorsForConditionField('prompt_tokens'),
    ['lt', 'lte', 'gt', 'gte', 'eq', 'ne'],
  );
  assert.deepEqual(getAllowedOperatorsForConditionField('stream'), ['eq', 'ne']);
  assert.deepEqual(getAllowedOperatorsForConditionField('has_image'), ['eq', 'ne']);
  assert.deepEqual(getAllowedOperatorsForConditionField('request_format'), ['eq', 'ne']);
  assert.deepEqual(getAllowedOperatorsForConditionField('reasoning_effort'), ['eq', 'ne']);
  assert.deepEqual(
    getAllowedOperatorsForConditionField('daily_time'),
    ['within', 'not_within'],
  );
  assert.deepEqual(
    getAllowedOperatorsForConditionField('request_header'),
    ['eq', 'ne', 'contains', 'not_contains', 'start_with', 'end_with'],
  );
});

test('getDefaultConditionItemForField seeds valid values and operators', () => {
  assert.deepEqual(getDefaultConditionItemForField('prompt_tokens'), {
    field: 'prompt_tokens',
    headerName: '',
    operator: 'lt',
    value: null,
  });
  assert.deepEqual(getDefaultConditionItemForField('stream'), {
    field: 'stream',
    headerName: '',
    operator: 'eq',
    value: true,
  });
  assert.deepEqual(getDefaultConditionItemForField('request_format'), {
    field: 'request_format',
    headerName: '',
    operator: 'eq',
    value: 'openai/chat_completions',
  });
  assert.deepEqual(getDefaultConditionItemForField('reasoning_effort'), {
    field: 'reasoning_effort',
    headerName: '',
    operator: 'eq',
    value: 'high',
  });
  assert.deepEqual(getDefaultConditionItemForField('daily_time'), {
    field: 'daily_time',
    headerName: '',
    operator: 'within',
    value: '09:00-18:00',
  });
  assert.deepEqual(getDefaultConditionItemForField('request_header'), {
    field: 'request_header',
    headerName: '',
    operator: 'eq',
    value: '',
  });
});

test('draftFromTargetWhen converts a flat group and keeps its logic', () => {
  const when: ModelRouteTargetWhen = {
    enabled: true,
    condition: {
      type: 'group',
      logic: 'or',
      conditions: [
        { type: 'condition', field: 'prompt_tokens', operator: 'gt', value: 1000 },
        {
          type: 'condition',
          field: 'request_header.X-Model',
          operator: 'start_with',
          value: 'claude',
        },
        { type: 'condition', field: 'daily_time', operator: 'within', value: '22:00-06:00' },
      ],
    },
  };

  const draft = draftFromTargetWhen(when);

  assert.equal(draft.enabled, true);
  assert.equal(draft.logic, 'or');
  assert.equal(draft.nested, false);
  assert.equal(draft.original, null);
  assert.deepEqual(draft.conditions, [
    { field: 'prompt_tokens', headerName: '', operator: 'gt', value: 1000 },
    {
      field: 'request_header',
      headerName: 'X-Model',
      operator: 'start_with',
      value: 'claude',
    },
    { field: 'daily_time', headerName: '', operator: 'within', value: '22:00-06:00' },
  ]);
});

test('draftFromTargetWhen falls back to an empty disabled draft', () => {
  assert.deepEqual(draftFromTargetWhen(null), createEmptyModelRouteTargetWhenDraft());
  assert.deepEqual(
    draftFromTargetWhen({ enabled: true, condition: null }),
    { ...createEmptyModelRouteTargetWhenDraft(), enabled: true },
  );
});

test('isNestedModelRouteCondition only flags groups below the root', () => {
  const flat: ModelRouteCondition = {
    type: 'group',
    logic: 'and',
    conditions: [
      { type: 'condition', field: 'stream', operator: 'eq', value: true },
    ],
  };
  const nested: ModelRouteCondition = {
    type: 'group',
    logic: 'and',
    conditions: [
      { type: 'condition', field: 'stream', operator: 'eq', value: true },
      {
        type: 'group',
        logic: 'or',
        conditions: [
          { type: 'condition', field: 'prompt_tokens', operator: 'lt', value: 100 },
        ],
      },
    ],
  };

  assert.equal(isNestedModelRouteCondition(null), false);
  assert.equal(isNestedModelRouteCondition(flat), false);
  assert.equal(isNestedModelRouteCondition(nested), true);
  assert.equal(isNestedModelRouteCondition(nested.conditions![1]), false);
});

test('draftFromTargetWhen preserves nested and unknown-field trees read-only', () => {
  const nested: ModelRouteCondition = {
    type: 'group',
    logic: 'or',
    conditions: [
      { type: 'condition', field: 'stream', operator: 'eq', value: true },
      {
        type: 'group',
        logic: 'and',
        conditions: [
          { type: 'condition', field: 'prompt_tokens', operator: 'lt', value: 10 },
        ],
      },
    ],
  };
  const nestedDraft = draftFromTargetWhen({ enabled: true, condition: nested });
  assert.equal(nestedDraft.nested, true);
  assert.equal(nestedDraft.logic, 'or');
  assert.deepEqual(nestedDraft.conditions, []);
  assert.equal(nestedDraft.original, nested);

  const unknownField: ModelRouteCondition = {
    type: 'group',
    logic: 'and',
    conditions: [
      { type: 'condition', field: 'future_field', operator: 'eq', value: 'x' },
    ],
  };
  const unknownDraft = draftFromTargetWhen({ enabled: false, condition: unknownField });
  assert.equal(unknownDraft.nested, true);
  assert.equal(unknownDraft.original, unknownField);
});

test('targetWhenFromDraft round-trips a flat group and drops empty gates', () => {
  const when: ModelRouteTargetWhen = {
    enabled: true,
    condition: {
      type: 'group',
      logic: 'and',
      conditions: [
        { type: 'condition', field: 'stream', operator: 'eq', value: true },
        { type: 'condition', field: 'reasoning_effort', operator: 'eq', value: 'high' },
      ],
    },
  };

  assert.deepEqual(targetWhenFromDraft(draftFromTargetWhen(when)), when);
  assert.equal(targetWhenFromDraft(createEmptyModelRouteTargetWhenDraft()), null);
});

test('targetWhenFromDraft keeps a disabled draft and drops incomplete rows', () => {
  const draft = createEmptyModelRouteTargetWhenDraft();
  draft.enabled = false;
  draft.conditions = [
    {
      field: 'request_header',
      headerName: 'X-Model',
      operator: 'contains',
      value: 'claude',
    },
    {
      field: 'request_header',
      headerName: ' ',
      operator: 'contains',
      value: 'ignored',
    },
  ];

  assert.deepEqual(targetWhenFromDraft(draft), {
    enabled: false,
    condition: {
      type: 'group',
      logic: 'and',
      conditions: [
        {
          type: 'condition',
          field: 'request_header.X-Model',
          operator: 'contains',
          value: 'claude',
        },
      ],
    },
  });
});

test('targetWhenFromDraft passes nested trees through until converted', () => {
  const nested: ModelRouteCondition = {
    type: 'group',
    logic: 'or',
    conditions: [
      {
        type: 'group',
        logic: 'and',
        conditions: [
          { type: 'condition', field: 'stream', operator: 'eq', value: true },
        ],
      },
    ],
  };
  const draft = draftFromTargetWhen({ enabled: true, condition: nested });
  assert.deepEqual(targetWhenFromDraft(draft), { enabled: true, condition: nested });

  draft.enabled = false;
  assert.deepEqual(targetWhenFromDraft(draft), { enabled: false, condition: nested });
});

test('flattenModelRouteConditions and countModelRouteConditions count leaves', () => {
  const nested: ModelRouteCondition = {
    type: 'group',
    logic: 'and',
    conditions: [
      { type: 'condition', field: 'stream', operator: 'eq', value: true },
      {
        type: 'group',
        logic: 'or',
        conditions: [
          { type: 'condition', field: 'has_image', operator: 'eq', value: true },
          { type: 'condition', field: 'daily_time', operator: 'within', value: '09:00-18:00' },
        ],
      },
    ],
  };

  assert.deepEqual(
    flattenModelRouteConditions(nested).map((condition) => condition.field),
    ['stream', 'has_image', 'daily_time'],
  );
  assert.equal(countModelRouteConditions(nested), 3);
  assert.equal(countModelRouteConditions(null), 0);
});

test('convertModelRouteTargetWhenDraftToSingleGroup flattens nested leaves', () => {
  const nested: ModelRouteCondition = {
    type: 'group',
    logic: 'or',
    conditions: [
      { type: 'condition', field: 'prompt_tokens', operator: 'gt', value: 500 },
      {
        type: 'group',
        logic: 'and',
        conditions: [
          {
            type: 'condition',
            field: 'request_header.X-Model',
            operator: 'eq',
            value: 'fast',
          },
        ],
      },
    ],
  };
  const converted = convertModelRouteTargetWhenDraftToSingleGroup(
    draftFromTargetWhen({ enabled: true, condition: nested }),
  );

  assert.equal(converted.nested, false);
  assert.equal(converted.logic, 'or');
  assert.equal(converted.original, null);
  assert.deepEqual(converted.conditions, [
    { field: 'prompt_tokens', headerName: '', operator: 'gt', value: 500 },
    {
      field: 'request_header',
      headerName: 'X-Model',
      operator: 'eq',
      value: 'fast',
    },
  ]);
  const plain = createEmptyModelRouteTargetWhenDraft();
  assert.equal(convertModelRouteTargetWhenDraftToSingleGroup(plain), plain);
});

test('validateModelRouteTargetWhen accepts a disabled empty draft', () => {
  assert.equal(validateModelRouteTargetWhen(createEmptyModelRouteTargetWhenDraft()), null);
});

test('validateModelRouteTargetWhen requires at least one condition when enabled', () => {
  const draft = createEmptyModelRouteTargetWhenDraft();
  draft.enabled = true;
  assert.deepEqual(validateModelRouteTargetWhen(draft), { code: 'noConditions' });
});

test('validateModelRouteTargetWhen checks prompt token integers', () => {
  const base = () => {
    const draft = createEmptyModelRouteTargetWhenDraft();
    draft.enabled = true;
    draft.conditions = [{ ...getDefaultConditionItemForField('prompt_tokens'), value: 0 }];
    return draft;
  };

  assert.equal(validateModelRouteTargetWhen(base()), null);
  const fractional = base();
  fractional.conditions[0].value = 1.5;
  assert.deepEqual(
    validateModelRouteTargetWhen(fractional),
    { code: 'promptTokens', index: 0 },
  );
  const negative = base();
  negative.conditions[0].value = -1;
  assert.deepEqual(validateModelRouteTargetWhen(negative), {
    code: 'promptTokens',
    index: 0,
  });
  const empty = base();
  empty.conditions[0].value = null;
  assert.deepEqual(validateModelRouteTargetWhen(empty), {
    code: 'promptTokens',
    index: 0,
  });
});

test('validateModelRouteTargetWhen checks boolean, format and text fields', () => {
  const single = (field: Parameters<typeof getDefaultConditionItemForField>[0]) => {
    const draft = createEmptyModelRouteTargetWhenDraft();
    draft.enabled = true;
    draft.conditions = [getDefaultConditionItemForField(field)];
    return draft;
  };

  const booleanDraft = single('stream');
  booleanDraft.conditions[0].value = 'yes';
  assert.deepEqual(validateModelRouteTargetWhen(booleanDraft), {
    code: 'boolean',
    index: 0,
  });

  for (const format of MODEL_ROUTE_REQUEST_FORMATS) {
    const formatDraft = single('request_format');
    formatDraft.conditions[0].value = format;
    assert.equal(validateModelRouteTargetWhen(formatDraft), null);
  }
  const badFormat = single('request_format');
  badFormat.conditions[0].value = 'openai/completions';
  assert.deepEqual(validateModelRouteTargetWhen(badFormat), {
    code: 'requestFormat',
    index: 0,
  });

  const emptyEffort = single('reasoning_effort');
  emptyEffort.conditions[0].value = '   ';
  assert.deepEqual(validateModelRouteTargetWhen(emptyEffort), {
    code: 'reasoningEffort',
    index: 0,
  });

  const invalidOperator = single('prompt_tokens');
  invalidOperator.conditions[0].operator = 'contains';
  assert.deepEqual(validateModelRouteTargetWhen(invalidOperator), {
    code: 'operator',
    index: 0,
  });
});

test('validateModelRouteTargetWhen checks daily time format and endpoints', () => {
  const draft = () => {
    const next = createEmptyModelRouteTargetWhenDraft();
    next.enabled = true;
    next.conditions = [getDefaultConditionItemForField('daily_time')];
    return next;
  };

  const valid = draft();
  valid.conditions[0].value = '22:00-06:00';
  assert.equal(validateModelRouteTargetWhen(valid), null);

  const badFormat = draft();
  badFormat.conditions[0].value = '9:00-18:00';
  assert.deepEqual(validateModelRouteTargetWhen(badFormat), {
    code: 'dailyTimeFormat',
    index: 0,
  });

  const sameEndpoints = draft();
  sameEndpoints.conditions[0].value = '09:00-09:00';
  assert.deepEqual(validateModelRouteTargetWhen(sameEndpoints), {
    code: 'dailyTimeRange',
    index: 0,
  });
});

test('validateModelRouteTargetWhen requires request header names and values', () => {
  const draft = () => {
    const next = createEmptyModelRouteTargetWhenDraft();
    next.enabled = true;
    next.conditions = [getDefaultConditionItemForField('request_header')];
    return next;
  };

  assert.deepEqual(validateModelRouteTargetWhen(draft()), { code: 'headerName', index: 0 });

  const noValue = draft();
  noValue.conditions[0].headerName = 'X-Model';
  assert.deepEqual(validateModelRouteTargetWhen(noValue), {
    code: 'headerValue',
    index: 0,
  });

  const valid = draft();
  valid.conditions[0].headerName = 'X-Model';
  valid.conditions[0].value = 'fast';
  assert.equal(validateModelRouteTargetWhen(valid), null);
});

test('validateModelRouteTargetWhen accepts a preserved nested tree', () => {
  const nested: ModelRouteCondition = {
    type: 'group',
    logic: 'and',
    conditions: [
      {
        type: 'group',
        logic: 'or',
        conditions: [
          { type: 'condition', field: 'stream', operator: 'eq', value: true },
        ],
      },
    ],
  };
  const draft = draftFromTargetWhen({ enabled: true, condition: nested });
  assert.equal(validateModelRouteTargetWhen(draft), null);
  draft.original = null;
  assert.deepEqual(validateModelRouteTargetWhen(draft), { code: 'noConditions' });
});

test('formatModelRouteConditionSummary renders readable flat and nested text', () => {
  const flat: ModelRouteCondition = {
    type: 'group',
    logic: 'and',
    conditions: [
      { type: 'condition', field: 'prompt_tokens', operator: 'gt', value: 1000 },
      { type: 'condition', field: 'stream', operator: 'eq', value: true },
    ],
  };
  assert.equal(
    formatModelRouteConditionSummary(flat, conditionT),
    'Prompt tokens > 1000 AND Stream = Yes',
  );

  const header: ModelRouteCondition = {
    type: 'group',
    logic: 'or',
    conditions: [
      {
        type: 'condition',
        field: 'request_header.User-Agent',
        operator: 'contains',
        value: 'Mozilla',
      },
      { type: 'condition', field: 'has_image', operator: 'ne', value: true },
    ],
  };
  assert.equal(
    formatModelRouteConditionSummary(header, conditionT),
    'Request header User-Agent contains Mozilla OR Has image != Yes',
  );

  const nested: ModelRouteCondition = {
    type: 'group',
    logic: 'and',
    conditions: [
      { type: 'condition', field: 'stream', operator: 'eq', value: true },
      {
        type: 'group',
        logic: 'or',
        conditions: [
          { type: 'condition', field: 'prompt_tokens', operator: 'lt', value: 100 },
          {
            type: 'condition',
            field: 'request_header.X-Model',
            operator: 'start_with',
            value: 'claude',
          },
        ],
      },
    ],
  };
  assert.equal(
    formatModelRouteConditionSummary(nested, conditionT),
    'Stream = Yes AND (Prompt tokens < 100 OR Request header X-Model starts with claude)',
  );
  assert.equal(formatModelRouteConditionSummary(null, conditionT), '');
});

test('formatModelRouteConditionSummary drops symbolic operator prefixes', () => {
  const symbolicT = ((key: string) => {
    if (key === 'plugins.routes.conditions.operators.gt') {
      return '> 大于';
    }
    if (key === 'plugins.routes.conditions.operators.eq') {
      return '= 等于';
    }
    return conditionLabels[key] ?? key;
  }) as unknown as TFunction;
  const condition: ModelRouteCondition = {
    type: 'group',
    logic: 'and',
    conditions: [
      { type: 'condition', field: 'prompt_tokens', operator: 'gt', value: 1000 },
      { type: 'condition', field: 'stream', operator: 'eq', value: true },
    ],
  };

  assert.equal(
    formatModelRouteConditionSummary(condition, symbolicT),
    'Prompt tokens 大于 1000 AND Stream 等于 Yes',
  );
});

test('formatModelRouterRetrySummary renders retry values and disabled 429 budget', () => {
  const retryTemplates: Record<string, string> = {
    'plugins.routes.settings.retrySummary':
      'Per-channel {{perProvider}} · Max {{maxRetry}} · Interval {{interval}}s · 429 budget {{budget}}s',
    'plugins.routes.settings.retrySummaryBudgetDisabled':
      'Per-channel {{perProvider}} · Max {{maxRetry}} · Interval {{interval}}s · 429 wait off',
  };
  const retryT = ((key: string, values?: Record<string, unknown>) => (
    (retryTemplates[key] ?? key).replace(
      /\{\{(\w+)\}\}/g,
      (_, name: string) => String(values?.[name] ?? ''),
    )
  )) as unknown as TFunction;
  const baseSettings = {
    per_provider_retry_count: 2,
    max_retry_count: 5,
    retry_interval_secs: 1,
    rate_limit_retry_budget_secs: 60,
  };

  assert.equal(
    formatModelRouterRetrySummary(baseSettings, retryT),
    'Per-channel 2 · Max 5 · Interval 1s · 429 budget 60s',
  );
  assert.equal(
    formatModelRouterRetrySummary(
      { ...baseSettings, rate_limit_retry_budget_secs: 0 },
      retryT,
    ),
    'Per-channel 2 · Max 5 · Interval 1s · 429 wait off',
  );
});

test('resolveModelRouteTargetModelInputValue shows aliases only for named models', () => {
  const models = [
    { id: 'gemini-4-neon', name: 'Gemini 4 Neon' },
    { id: 'claude-sonnet-4-6', name: '' },
    { id: 'same-name', name: 'same-name' },
  ];

  assert.equal(
    resolveModelRouteTargetModelInputValue('gemini-4-neon', models),
    'Gemini 4 Neon',
  );
  assert.equal(
    resolveModelRouteTargetModelInputValue('claude-sonnet-4-6', models),
    'claude-sonnet-4-6',
  );
  assert.equal(
    resolveModelRouteTargetModelInputValue('same-name', models),
    'same-name',
  );
  assert.equal(
    resolveModelRouteTargetModelInputValue('hand-typed-custom-id', models),
    'hand-typed-custom-id',
  );
  assert.equal(resolveModelRouteTargetModelInputValue('', models), '');
  assert.equal(
    resolveModelRouteTargetModelInputValue('gemini-4-neon', []),
    'gemini-4-neon',
  );
});

test('resolveModelRouteTargetModelIdFromInput maps aliases back to model ids', () => {
  const models = [
    { id: 'gemini-4-neon', name: 'Gemini 4 Neon' },
    { id: 'claude-sonnet-4-6', name: '' },
    { id: 'alias-collision', name: 'claude-sonnet-4-6' },
  ];

  assert.equal(
    resolveModelRouteTargetModelIdFromInput('gemini-4-neon', models),
    'gemini-4-neon',
  );
  assert.equal(
    resolveModelRouteTargetModelIdFromInput('Gemini 4 Neon', models),
    'gemini-4-neon',
  );
  assert.equal(
    resolveModelRouteTargetModelIdFromInput('claude-sonnet-4-6', models),
    'claude-sonnet-4-6',
  );
  assert.equal(
    resolveModelRouteTargetModelIdFromInput('hand-typed-custom-id', models),
    'hand-typed-custom-id',
  );
  assert.equal(resolveModelRouteTargetModelIdFromInput('', models), '');
});

test('collectModelRoutePresets and findModelRoutePresetById reflect hot-updated non-chat presets', () => {
  const remotePreset = {
    id: 'remote-realtime-video',
    name: 'Remote Realtime Video',
    developer: 'openai',
    modelType: 'video',
    protocols: ['openai-video'],
    modalities: { input: ['text'], output: ['video'] },
    contextLimit: 8192,
    outputLimit: 2048,
  };
  try {
    assert.equal(updateNonChatPresetModels([remotePreset]), true);

    const collected = collectModelRoutePresets(
      { '@ai-sdk/openai': [presetFixture({ id: 'gpt-chat-test', name: 'GPT Chat Test' })] },
      { developer: 'openai', modelType: 'video' },
    );
    assert.deepEqual(
      collected.map((preset) => preset.id),
      ['remote-realtime-video'],
    );
    assert.equal(
      (collected[0] as { contextLimit?: number | null } | undefined)?.contextLimit,
      8192,
    );

    const found = findModelRoutePresetById(' REMOTE-REALTIME-VIDEO ', {
      '@ai-sdk/openai': [presetFixture({ id: 'gpt-chat-test' })],
    });
    assert.equal(found?.id, 'remote-realtime-video');
    assert.equal(found?.modelType, 'video');
    assert.equal(found?.developer, 'openai');
    const foundFields = found ? presetModelToRouteFields(found) : null;
    assert.equal(foundFields?.modelType, 'video');
    assert.equal(foundFields?.displayName, 'Remote Realtime Video');
  } finally {
    resetNonChatPresetModelsToDefaults();
  }

  assert.equal(findModelRoutePresetById('remote-realtime-video', {}), undefined);
  assert.ok(findModelRoutePresetById('dall-e-3', {}));
});
