/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  collectPresetModelsForDeveloper,
  collectPresetReasoningEfforts,
  computePriorityWeightPreview,
  countAvailableRouteChannels,
  DEFAULT_MODEL_ROUTE_CARD,
  deriveModelRouterEndpoints,
  filterModelRoutePreviewGroups,
  filterModelRoutes,
  groupModelRoutesByFamily,
  inferImportedModelDeveloper,
  inferModelFamily,
  inferPluginProtocolLabel,
  mergeModelRouteCost,
  MODEL_ROUTE_REASONING_EFFORTS,
  normalizeModelRouteCard,
  normalizeModelRouteCost,
  presetModelToRouteFields,
  resolveModelRouteDeveloper,
} from '../../../../../features/coding/plugins/utils/modelRouteHelpers.ts';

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
  cost?: {
    input?: number;
    output?: number;
    cacheRead?: number;
    cacheWrite?: number;
    cache_read?: number;
    cache_write?: number;
  };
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
  cost: patch.cost,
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

test('normalizeModelRouteCost keeps non-negative finite prices and drops the rest', () => {
  assert.equal(normalizeModelRouteCost(null), null);
  assert.equal(normalizeModelRouteCost(undefined), null);
  assert.equal(normalizeModelRouteCost({}), null);
  assert.equal(
    normalizeModelRouteCost({ input: -1, output: Number.NaN, cacheRead: Infinity }),
    null,
  );
  assert.deepEqual(
    normalizeModelRouteCost({ input: 1.25, output: 0, cacheRead: 0.1 }),
    { input: 1.25, output: 0, cacheRead: 0.1 },
  );
  // `0` is a real price and must survive; `-0` normalizes to `0`.
  assert.deepEqual(normalizeModelRouteCost({ input: 0 }), { input: 0 });
  assert.deepEqual(normalizeModelRouteCost({ input: -0 }), { input: 0 });
  // Snake_case cache spellings from gateway payloads are accepted.
  assert.deepEqual(
    normalizeModelRouteCost({ cache_read: 0.03, cache_write: 0.15 }),
    { cacheRead: 0.03, cacheWrite: 0.15 },
  );
});

test('mergeModelRouteCost lets a primary zero win and falls back per field', () => {
  assert.deepEqual(
    mergeModelRouteCost(
      { input: 0, output: 2 },
      { input: 5, output: 10, cacheRead: 0.5 },
    ),
    { input: 0, output: 2, cacheRead: 0.5 },
  );
  assert.deepEqual(
    mergeModelRouteCost({ cache_read: 0.2 }, null),
    { cacheRead: 0.2 },
  );
  assert.deepEqual(
    mergeModelRouteCost(null, { cacheWrite: 0 }),
    { cacheWrite: 0 },
  );
  assert.equal(mergeModelRouteCost(null, null), null);
});

test('presetModelToRouteFields maps preset cost and normalizeModelRouteCard preserves it', () => {
  assert.equal(DEFAULT_MODEL_ROUTE_CARD.cost, null);

  const fields = presetModelToRouteFields(presetFixture({
    id: 'cost-test',
    cost: { input: 1.5, output: 6, cache_read: 0.15, cacheWrite: 0.75 },
  }));
  assert.deepEqual(fields.modelCard.cost, {
    input: 1.5,
    output: 6,
    cacheRead: 0.15,
    cacheWrite: 0.75,
  });

  assert.equal(normalizeModelRouteCard(null).cost, null);
  assert.deepEqual(
    normalizeModelRouteCard({ cost: { input: 0, output: -1 } }).cost,
    { input: 0 },
  );
  assert.deepEqual(
    normalizeModelRouteCard({ cost: { cache_write: 0 } }).cost,
    { cacheWrite: 0 },
  );
});
