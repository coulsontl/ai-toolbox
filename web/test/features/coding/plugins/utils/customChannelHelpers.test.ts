/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { TFunction } from 'i18next';

import type {
  ChannelKeyQuotaSnapshot,
  ChannelQuotaItem,
  ChannelQuotaRecord,
  ChannelScheduleStrategy,
  CustomBodyOverride,
  CustomChannelEndpointOverride,
  CustomChannelModelProtocol,
  CustomChannelProtocol,
  CustomChannelView,
  CustomHeaderOverride,
  DetectedCustomChannelEndpoint,
  PluginAccountSummary,
  PluginProviderModel,
  PluginProviderRow,
  PluginUsage,
  PluginUsageWindow,
  ReasoningEffortMappingRule,
} from '../../../../../services/pluginsApi.ts';
import {
  appendCustomChannelApiKeys,
  applyEndpointPreset,
  buildChannelTableGridLayout,
  canDeleteCustomChannelApiKeys,
  canDisableCustomChannelApiKey,
  CHANNEL_OPTIONAL_COLUMNS,
  CHANNEL_SCHEDULE_STRATEGIES,
  CHANNEL_TABLE_COLUMN_SPECS,
  collectAllChannelTags,
  collectChannelModelOptions,
  collectChannelStatusCounts,
  collectChannelTagCounts,
  collectPresetModelsForProtocol,
  computeChannelKeyRef,
  computeChannelStats,
  computeCommonChannelTags,
  countEnabledCustomChannelApiKeys,
  CUSTOM_CHANNEL_CHAT_PROTOCOLS,
  CUSTOM_CHANNEL_ENDPOINT_PRESETS,
  CUSTOM_CHANNEL_PROTOCOL_DEFAULT_PATHS,
  CUSTOM_CHANNEL_PROTOCOL_GROUPS,
  CUSTOM_CHANNEL_PROTOCOL_NPM,
  CUSTOM_CHANNEL_PROTOCOLS,
  customChannelKeyStrategyLabel,
  customChannelKeyStrategyShortLabel,
  customChannelModelAliasLabel,
  customChannelToProviderRow,
  DEFAULT_CHANNEL_COLUMN_VISIBILITY,
  defaultEndpointPathForProtocol,
  diffBulkChannelTags,
  ENDPOINT_PROTOCOL_BADGE_LIMIT,
  filterChannelRows,
  filterCustomChannelModels,
  filterFetchedCustomChannelModels,
  findBlockingModelProtocolsForEndpointRemoval,
  formatChannelQuotaCurrency,
  formatChannelQuotaItemDisplay,
  formatChannelQuotaKeyPreview,
  formatChannelQuotaNumber,
  formatChannelQuotaPercent,
  formatCustomChannelKeyPreview,
  getChannelQuotaItemPercent,
  getChannelRowStatus,
  getChannelRowTags,
  getCustomChannelOrigin,
  groupCustomChannelProtocols,
  isBlankHeaderOverride,
  isCustomChannelProvider,
  isMeaningfulBodyOverride,
  isMeaningfulHeaderOverride,
  maskCustomChannelApiKey,
  matchChannelQuotaEntryForKey,
  mergeCustomChannelModels,
  mergeDetectedChannelEndpoints,
  normalizeChannelColumnVisibility,
  normalizeChannelTags,
  normalizeCustomChannelModel,
  normalizeReasoningEffortMapping,
  parseBodyOverrideValue,
  parseCustomChannelApiKeys,
  parseCustomChannelModelIds,
  pluginAccountStrategyLabel,
  resolveCustomChannelSupportedProtocols,
  resolvePluginProviderSupportedProtocols,
  sanitizeHeaderOverrides,
  summarizeChannelQuotaSnapshot,
  summarizeCustomChannelQuota,
  summarizeEndpointProtocolBadges,
  summarizePluginChannelQuota,
  validateCustomChannelEndpointOverride,
  validateCustomChannelModelProtocol,
  validateReasoningEffortMapping,
  type ChannelColumnVisibility,
  type ChannelListRow,
} from '../../../../../features/coding/plugins/utils/customChannelHelpers.ts';

const channelFixture = (patch: Partial<CustomChannelView> = {}): CustomChannelView => ({
  id: 'custom-deepseek',
  name: 'DeepSeek 主渠道',
  protocol: 'openai-chat',
  baseUrl: 'https://api.deepseek.com/v1',
  hasApiKey: true,
  apiKeyPreview: 'sk-...a1b2',
  keyCount: 1,
  apiKeyPreviews: ['sk-...a1b2'],
  apiKeys: ['sk-live-a1b2'],
  disabledApiKeys: [],
  headerOverrides: [],
  bodyOverrides: [],
  transformOptions: {
    forceArrayInstructions: false,
    forceArrayInputs: false,
    forceArrayStop: false,
    replaceDeveloperRoleWithSystem: false,
    reasoningEffortMapping: [],
  },
  keyStrategy: 'round_robin',
  autoSyncModels: false,
  autoSyncModelPattern: '',
  models: [
    { id: 'deepseek-chat', name: 'DeepSeek Chat', apiId: 'deepseek-chat' },
    { id: 'deepseek-reasoner', name: 'DeepSeek Reasoner', apiId: 'deepseek-reasoner' },
  ],
  enabled: true,
  remark: '低价通道',
  tags: [],
  referencedRouteCount: 0,
  createdAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
  ...patch,
});

const pluginRowFixture = (patch: Partial<PluginProviderRow> = {}): PluginProviderRow => ({
  id: 'plugin-anthropic',
  spec: 'magpie:anthropic',
  name: 'Anthropic',
  npm: '@ai-sdk/anthropic',
  api: '',
  methods: [],
  single: false,
  icon: '',
  usage: true,
  checkin: false,
  calls: false,
  renews: false,
  renewLead: 0,
  rotating: false,
  options: [],
  signedIn: true,
  authType: 'oauth',
  accountId: 'user@example.com',
  fellBack: false,
  listError: '',
  accounts: [],
  models: [],
  ...patch,
});

test('customChannelToProviderRow projects a custom channel into plugin shape', () => {
  const row = customChannelToProviderRow(channelFixture());

  assert.equal(row.id, 'custom-deepseek');
  assert.equal(row.kind, 'custom');
  assert.equal(row.spec, 'builtin:custom-channel');
  assert.equal(row.npm, '@ai-sdk/openai-compatible');
  assert.equal(row.api, 'https://api.deepseek.com/v1');
  assert.equal(row.signedIn, true);
  assert.equal(row.name, 'DeepSeek 主渠道');
  assert.equal(row.models.length, 2);
  assert.equal(row.models[0].id, 'deepseek-chat');
  assert.equal(row.models[0].apiId, 'deepseek-chat');
  assert.equal(row.models[0].npm, '@ai-sdk/openai-compatible');
  assert.deepEqual(row.models[0].outputs, ['text']);
  assert.equal(row.models[0].outputsSaid, true);
});

test('customChannelToProviderRow passes through channel tags', () => {
  const tagged = customChannelToProviderRow(channelFixture({ tags: ['生产', '备用'] }));
  assert.deepEqual(tagged.tags, ['生产', '备用']);
  assert.deepEqual(customChannelToProviderRow(channelFixture()).tags, []);
});

test('customChannelToProviderRow falls back to the model id when apiId is empty', () => {
  const row = customChannelToProviderRow(channelFixture({
    models: [{ id: 'alias-model', name: '', apiId: '' }],
  }));
  assert.equal(row.models[0].name, 'alias-model');
  assert.equal(row.models[0].apiId, 'alias-model');
});

test('customChannelToProviderRow maps every protocol to its AI SDK package', () => {
  const expected = {
    'openai-chat': '@ai-sdk/openai-compatible',
    'openai-responses': '@ai-sdk/openai',
    anthropic: '@ai-sdk/anthropic',
    gemini: '@ai-sdk/google',
  } as const;
  for (const [protocol, npm] of Object.entries(expected)) {
    const row = customChannelToProviderRow(
      channelFixture({ protocol: protocol as CustomChannelView['protocol'] }),
    );
    assert.equal(row.npm, npm);
    assert.equal(row.models[0].npm, npm);
  }
  for (const protocol of CUSTOM_CHANNEL_PROTOCOLS) {
    const row = customChannelToProviderRow(channelFixture({ protocol }));
    assert.equal(row.npm, CUSTOM_CHANNEL_PROTOCOL_NPM[protocol]);
    assert.equal(row.models[0].npm, CUSTOM_CHANNEL_PROTOCOL_NPM[protocol]);
    assert.ok(row.npm.length > 0);
  }
});

test('isCustomChannelProvider detects projected, spec-based and prefixed rows', () => {
  assert.equal(isCustomChannelProvider(null), false);
  assert.equal(isCustomChannelProvider(pluginRowFixture()), false);
  assert.equal(isCustomChannelProvider(pluginRowFixture({ kind: 'custom' })), true);
  assert.equal(
    isCustomChannelProvider(pluginRowFixture({ spec: 'builtin:custom-channel' })),
    true,
  );
  assert.equal(isCustomChannelProvider(pluginRowFixture({ id: 'custom-abc' })), true);
});

test('getCustomChannelOrigin extracts the origin and tolerates invalid URLs', () => {
  assert.equal(getCustomChannelOrigin('https://api.deepseek.com/v1'), 'https://api.deepseek.com');
  assert.equal(getCustomChannelOrigin('http://127.0.0.1:8080/v1/chat'), 'http://127.0.0.1:8080');
  assert.equal(getCustomChannelOrigin(' relay.example.com/v1 '), 'relay.example.com/v1');
  assert.equal(getCustomChannelOrigin(''), '');
});

test('normalizeCustomChannelModel trims and fills optional fields', () => {
  assert.deepEqual(
    normalizeCustomChannelModel({ id: ' my-model ', apiId: ' upstream-model ' }),
    { id: 'my-model', name: 'my-model', apiId: 'upstream-model' },
  );
  assert.deepEqual(
    normalizeCustomChannelModel({ id: 'my-model', name: ' Display ', apiId: '' }),
    { id: 'my-model', name: 'Display', apiId: 'my-model' },
  );
});

test('parseCustomChannelModelIds accepts comma, Chinese comma, newlines and semicolons', () => {
  assert.deepEqual(
    parseCustomChannelModelIds(
      'model-a, model-b，model-c\nmodel-d;model-e；model-f\n\n model-a ',
    ),
    ['model-a', 'model-b', 'model-c', 'model-d', 'model-e', 'model-f'],
  );
  assert.deepEqual(parseCustomChannelModelIds('   '), []);
});

test('mergeCustomChannelModels appends unseen ids without overwriting existing ones', () => {
  const current = [{ id: 'model-a', name: 'A', apiId: 'model-a' }];
  const merged = mergeCustomChannelModels(current, [
    { id: 'model-a', name: 'A duplicate', apiId: 'other-a' },
    { id: ' model-b ', name: '', apiId: 'upstream-b' },
  ]);

  assert.deepEqual(merged, [
    { id: 'model-a', name: 'A', apiId: 'model-a' },
    { id: 'model-b', name: 'model-b', apiId: 'upstream-b' },
  ]);
});

test('customChannelModelAliasLabel shows the upstream arrow only when aliased', () => {
  assert.equal(
    customChannelModelAliasLabel({ id: 'model-a', apiId: 'model-a' }),
    'model-a',
  );
  assert.equal(
    customChannelModelAliasLabel({ id: 'model-a', apiId: '' }),
    'model-a',
  );
  assert.equal(
    customChannelModelAliasLabel({ id: 'model-a', apiId: 'upstream-a' }),
    'model-a → upstream-a',
  );
});

test('filterCustomChannelModels searches id, display name and upstream alias', () => {
  const models = [
    { id: 'alpha', name: 'Alpha Chat', apiId: 'upstream-alpha' },
    { id: 'beta', name: 'Beta', apiId: 'beta' },
  ];

  assert.deepEqual(
    filterCustomChannelModels(models, 'upstream').map((model) => model.id),
    ['alpha'],
  );
  assert.deepEqual(
    filterCustomChannelModels(models, 'BETA').map((model) => model.id),
    ['beta'],
  );
  assert.equal(filterCustomChannelModels(models, '  ').length, 2);
});

test('filterFetchedCustomChannelModels applies search and the missing-only switch', () => {
  const fetched = [
    { id: 'model-a', name: 'Model A', ownedBy: 'vendor-a' },
    { id: 'model-b', name: null, ownedBy: null },
  ];
  const existing = new Set(['model-a']);

  assert.deepEqual(
    filterFetchedCustomChannelModels(fetched, existing, { onlyMissing: true })
      .map((model) => model.id),
    ['model-b'],
  );
  assert.deepEqual(
    filterFetchedCustomChannelModels(fetched, existing, { search: 'vendor' })
      .map((model) => model.id),
    ['model-a'],
  );
  assert.deepEqual(
    filterFetchedCustomChannelModels(fetched, existing, {
      search: 'MODEL-B',
      onlyMissing: true,
    }).map((model) => model.id),
    ['model-b'],
  );
});

const channelRow = (patch: {
  channel?: CustomChannelView | null;
  accountCount?: number;
  provider?: Partial<PluginProviderRow>;
}): ChannelListRow => {
  const customChannel = patch.channel === undefined
    ? null
    : patch.channel;
  return {
    provider: customChannel
      ? customChannelToProviderRow(customChannel)
      : pluginRowFixture(patch.provider),
    customChannel,
    accountCount: patch.accountCount ?? 0,
  };
};

test('filterChannelRows hides accountless plugin rows but keeps custom channels', () => {
  const rows = [
    channelRow({ provider: { id: 'p-empty', name: 'Empty plugin' }, accountCount: 0 }),
    channelRow({ provider: { id: 'p-signed', name: 'Signed plugin' }, accountCount: 2 }),
    channelRow({ channel: channelFixture() }),
  ];

  assert.deepEqual(
    filterChannelRows(rows).map((row) => row.provider.id),
    ['p-signed', 'custom-deepseek'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { showEmptyPlugins: true }).map((row) => row.provider.id),
    ['p-empty', 'p-signed', 'custom-deepseek'],
  );
});

test('filterChannelRows keeps dynamic loading placeholders visible until a status filter narrows them', () => {
  const rows: ChannelListRow[] = [
    {
      ...channelRow({
        provider: {
          id: '__loading_plugin__:dyn',
          name: 'Dynamic Plugin',
          spec: 'magpie:dyn',
        },
        accountCount: 0,
      }),
      loadingPlaceholder: true,
      loadingPlaceholderDynamic: true,
    },
    {
      ...channelRow({
        provider: { id: 'p-placeholder', name: 'Static placeholder' },
        accountCount: 0,
      }),
      loadingPlaceholder: true,
    },
    channelRow({ provider: { id: 'p-empty', name: 'Empty plugin' }, accountCount: 0 }),
    channelRow({ provider: { id: 'p-signed', name: 'Signed plugin' }, accountCount: 2 }),
    channelRow({ channel: channelFixture() }),
  ];

  assert.deepEqual(
    filterChannelRows(rows).map((row) => row.provider.id),
    ['__loading_plugin__:dyn', 'p-signed', 'custom-deepseek'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { source: 'plugin' }).map((row) => row.provider.id),
    ['__loading_plugin__:dyn', 'p-signed'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { statuses: ['active'] }).map((row) => row.provider.id),
    ['p-signed', 'custom-deepseek'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { statuses: ['unsigned'] }).map((row) => row.provider.id),
    ['__loading_plugin__:dyn', 'p-placeholder', 'p-empty'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { search: 'dynamic' }).map((row) => row.provider.id),
    ['__loading_plugin__:dyn'],
  );
});

test('filterChannelRows applies the source segment', () => {
  const rows = [
    channelRow({ provider: { id: 'p-signed', name: 'Signed plugin' }, accountCount: 2 }),
    channelRow({ channel: channelFixture() }),
  ];

  assert.deepEqual(
    filterChannelRows(rows, { source: 'plugin' }).map((row) => row.provider.id),
    ['p-signed'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { source: 'custom' }).map((row) => row.provider.id),
    ['custom-deepseek'],
  );
  assert.equal(filterChannelRows(rows, { source: 'all' }).length, 2);
});

test('filterChannelRows searches channel fields, protocol, remark and models', () => {
  const rows = [
    channelRow({
      provider: { id: 'p-anthropic', name: 'Claude Main', spec: 'magpie:anthropic' },
      accountCount: 1,
    }),
    channelRow({ channel: channelFixture() }),
  ];
  const search = (value: string) => filterChannelRows(rows, { search: value })
    .map((row) => row.provider.id);

  assert.deepEqual(search('claude'), ['p-anthropic']);
  assert.deepEqual(search('magpie:anthropic'), ['p-anthropic']);
  assert.deepEqual(search('openai-chat'), ['custom-deepseek']);
  assert.deepEqual(search('低价通'), ['custom-deepseek']);
  assert.deepEqual(search('sk-...a1b2'), ['custom-deepseek']);
  assert.deepEqual(search('REASONER'), ['custom-deepseek']);
  assert.deepEqual(search('deepseek.com'), ['custom-deepseek']);
});

test('normalizeChannelTags trims, drops blanks and dedupes in order', () => {
  assert.deepEqual(normalizeChannelTags(undefined), []);
  assert.deepEqual(normalizeChannelTags([]), []);
  assert.deepEqual(
    normalizeChannelTags([' 生产 ', '', '   ', '备用', '生产', ' 备用', '海外']),
    ['生产', '备用', '海外'],
  );
});

test('getChannelRowTags prefers custom channel tags and normalizes them', () => {
  const customRow: ChannelListRow = {
    provider: pluginRowFixture({ id: 'custom-a', tags: ['provider-tag'] }),
    customChannel: channelFixture({
      id: 'custom-a',
      tags: [' custom-tag ', 'custom-tag', ''],
    }),
    accountCount: 1,
  };
  assert.deepEqual(getChannelRowTags(customRow), ['custom-tag']);

  const pluginRow = channelRow({
    provider: { id: 'p-tagged', tags: [' 插件 ', '备用', '插件'] },
    accountCount: 1,
  });
  assert.deepEqual(getChannelRowTags(pluginRow), ['插件', '备用']);
  assert.deepEqual(getChannelRowTags(channelRow({ channel: channelFixture() })), []);
});

test('collectChannelTagCounts counts channels per tag and sorts stably', () => {
  const rows = [
    channelRow({
      provider: { id: 'p-b', tags: ['beta', 'alpha', 'beta', ' '] },
      accountCount: 1,
    }),
    channelRow({
      provider: { id: 'p-a', tags: ['alpha', 'gamma'] },
      accountCount: 1,
    }),
    channelRow({ channel: channelFixture({ tags: ['gamma', 'alpha'] }) }),
  ];

  assert.deepEqual(collectChannelTagCounts(rows), [
    { tag: 'alpha', count: 3 },
    { tag: 'beta', count: 1 },
    { tag: 'gamma', count: 2 },
  ]);
  assert.deepEqual(collectAllChannelTags(rows), ['alpha', 'beta', 'gamma']);
  assert.deepEqual(collectAllChannelTags([]), []);
});

test('computeCommonChannelTags intersects selected rows in first-row order', () => {
  const rows = [
    channelRow({
      provider: { id: 'p-1', tags: ['beta', 'alpha', 'shared'] },
      accountCount: 1,
    }),
    channelRow({
      provider: { id: 'p-2', tags: ['shared', 'beta', 'extra'] },
      accountCount: 1,
    }),
    channelRow({
      channel: channelFixture({ id: 'custom-1', tags: ['alpha', 'shared'] }),
    }),
  ];

  assert.deepEqual(computeCommonChannelTags(rows, ['p-1', 'p-2']), ['beta', 'shared']);
  assert.deepEqual(computeCommonChannelTags(rows, ['p-2', 'p-1']), ['shared', 'beta']);
  assert.deepEqual(computeCommonChannelTags(rows, ['custom-1', 'p-1']), ['alpha', 'shared']);
  assert.deepEqual(
    computeCommonChannelTags(rows, ['p-1', 'missing']),
    ['beta', 'alpha', 'shared'],
  );
  assert.deepEqual(computeCommonChannelTags(rows, []), []);
  assert.deepEqual(computeCommonChannelTags(rows, ['p-1', 'custom-1', 'p-2']), ['shared']);
});

test('diffBulkChannelTags computes additions and removals from common tags', () => {
  assert.deepEqual(diffBulkChannelTags(['a', 'b'], ['b', 'c']), {
    addTags: ['c'],
    removeTags: ['a'],
  });
  assert.deepEqual(diffBulkChannelTags([], ['a', 'a', ' b ']), {
    addTags: ['a', 'b'],
    removeTags: [],
  });
  assert.deepEqual(diffBulkChannelTags(['a', 'b'], ['a', 'b']), {
    addTags: [],
    removeTags: [],
  });
  assert.deepEqual(diffBulkChannelTags(['a', 'b'], []), {
    addTags: [],
    removeTags: ['a', 'b'],
  });
  assert.deepEqual(diffBulkChannelTags([' a ', 'a', ''], ['a', 'a']), {
    addTags: [],
    removeTags: [],
  });
});

test('filterChannelRows filters by tag and searches tag names', () => {
  const rows = [
    channelRow({
      provider: { id: 'p-prod', name: 'Prod Claude', tags: ['生产', 'VIP'] },
      accountCount: 1,
    }),
    channelRow({
      channel: channelFixture({ id: 'custom-deepseek', tags: ['备用', '生产'] }),
    }),
    channelRow({ provider: { id: 'p-untagged', name: 'Plain' }, accountCount: 1 }),
  ];

  assert.deepEqual(
    filterChannelRows(rows, { tag: '生产' }).map((row) => row.provider.id),
    ['p-prod', 'custom-deepseek'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { tag: ' 备用 ' }).map((row) => row.provider.id),
    ['custom-deepseek'],
  );
  assert.deepEqual(filterChannelRows(rows, { tag: '不存在' }), []);
  assert.deepEqual(
    filterChannelRows(rows, { tag: '生产', source: 'custom' }).map((row) => row.provider.id),
    ['custom-deepseek'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { tag: '   ' }).map((row) => row.provider.id),
    ['p-prod', 'custom-deepseek', 'p-untagged'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { search: '备用' }).map((row) => row.provider.id),
    ['custom-deepseek'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { search: 'vip' }).map((row) => row.provider.id),
    ['p-prod'],
  );
});

test('computeChannelStats counts channels, empty plugins and models', () => {
  const rows = [
    channelRow({ provider: { id: 'p-empty' }, accountCount: 0 }),
    channelRow({ provider: { id: 'p-signed' }, accountCount: 2 }),
    channelRow({ channel: channelFixture() }),
  ];

  assert.deepEqual(computeChannelStats(rows), {
    channels: 3,
    models: 2,
    pluginChannels: 2,
    customChannels: 1,
    emptyPluginChannels: 1,
  });
});

test('collectPresetModelsForProtocol reads the protocol npm group and dedupes', () => {
  const presetMap = {
    '@ai-sdk/openai-compatible': [
      { id: 'model-a', name: 'Model A' },
      { id: 'MODEL-A', name: 'Duplicate' },
      { id: 'model-b', name: 'Model B' },
    ],
    '@ai-sdk/anthropic': [{ id: 'claude-test', name: 'Claude Test' }],
  };

  assert.deepEqual(
    collectPresetModelsForProtocol(presetMap, 'openai-chat').map((preset) => preset.id),
    ['model-a', 'model-b'],
  );
  assert.deepEqual(
    collectPresetModelsForProtocol(presetMap, 'anthropic').map((preset) => preset.id),
    ['claude-test'],
  );
  assert.deepEqual(collectPresetModelsForProtocol(presetMap, 'gemini'), []);
  // Non-chat protocols never read the L1 chat npm map.
  const seedance = collectPresetModelsForProtocol(presetMap, 'seedance-video');
  assert.deepEqual(
    seedance.map((preset) => preset.id),
    [
      'doubao-seedance-2-5-260628',
      'doubao-seedance-2-0-260128',
      'doubao-seedance-2-0-fast-260128',
      'doubao-seedance-2-0-mini-260615',
      'doubao-seedance-1-0-pro-250528',
      'doubao-seedance-1-0-pro-fast-251015',
    ],
  );
  assert.equal(seedance.some((preset) => preset.id === 'model-a'), false);
});

test('collectPresetModelsForProtocol serves curated non-chat presets for every non-chat protocol', () => {
  const presetMap = {
    '@ai-sdk/openai': [{ id: 'gpt-test', name: 'GPT Test' }],
  };
  const idsFor = (protocol: CustomChannelProtocol) =>
    collectPresetModelsForProtocol(presetMap, protocol).map((preset) => preset.id);

  // Embeddings: vendor-specific protocol plus OpenAI-compatible fallbacks.
  assert.ok(idsFor('openai-embeddings').includes('text-embedding-3-large'));
  assert.ok(idsFor('openai-embeddings').includes('qwen3-embedding-8b'));
  assert.ok(idsFor('jina-embeddings').includes('jina-embeddings-v4'));
  assert.ok(idsFor('gemini-embeddings').includes('gemini-embedding-2'));
  assert.equal(
    idsFor('openai-embeddings').some((id) => id === 'gpt-test'),
    false,
  );

  // Rerank.
  const rerank = idsFor('jina-rerank');
  assert.ok(rerank.includes('jina-reranker-v3'));
  assert.ok(rerank.includes('rerank-v3.5'));
  assert.ok(rerank.includes('qwen3-reranker-8b'));

  // Image generation and editing.
  const imageGeneration = idsFor('openai-image-generation');
  assert.ok(imageGeneration.includes('dall-e-3'));
  assert.ok(imageGeneration.includes('gpt-image-2'));
  const imageEdit = idsFor('openai-image-edit');
  assert.ok(imageEdit.includes('gpt-image-2'));
  assert.ok(imageEdit.includes('qwen-image-edit'));
  assert.equal(imageEdit.includes('dall-e-3'), false);

  // Video.
  const openaiVideo = idsFor('openai-video');
  assert.ok(openaiVideo.includes('sora-2'));
  assert.ok(openaiVideo.includes('doubao-seedance-2-5-260628'));
  assert.equal(openaiVideo.includes('gpt-test'), false);
  const seedance = idsFor('seedance-video');
  assert.ok(seedance.includes('doubao-seedance-2-5-260628'));
  assert.equal(seedance.includes('sora-2'), false);

  // Audio.
  assert.ok(idsFor('openai-audio-speech').includes('tts-1'));
  assert.ok(idsFor('openai-audio-transcriptions').includes('whisper-1'));
  assert.ok(idsFor('openai-audio-translations').includes('whisper-1'));
  assert.equal(idsFor('openai-audio-translations').includes('gpt-4o-transcribe'), false);

  // Decision bridges.
  const systemone = idsFor('typesafe-systemone');
  assert.ok(systemone.includes('decider'));
  assert.ok(systemone.includes('system-one'));
  assert.deepEqual(idsFor('openai-decisions'), ['decider']);

  // Every non-chat protocol is non-empty, deduped and only lists matching presets.
  for (const protocol of CUSTOM_CHANNEL_PROTOCOLS) {
    if (CUSTOM_CHANNEL_CHAT_PROTOCOLS.includes(protocol)) {
      continue;
    }
    const presets = collectPresetModelsForProtocol(presetMap, protocol);
    assert.ok(presets.length > 0, `${protocol} must offer presets`);
    const ids = presets.map((preset) => preset.id.toLowerCase());
    assert.equal(new Set(ids).size, ids.length, `${protocol} presets must be deduped`);
    for (const preset of presets) {
      assert.ok(
        (preset as { protocols?: readonly string[] }).protocols?.includes(protocol),
        `${preset.id} must declare protocol ${protocol}`,
      );
    }
  }

  // Chat protocols keep reading only their npm group.
  assert.deepEqual(idsFor('openai-responses'), ['gpt-test']);
  assert.deepEqual(collectPresetModelsForProtocol({}, 'openai-chat'), []);
  assert.deepEqual(collectPresetModelsForProtocol({}, 'anthropic'), []);
});

test('formatCustomChannelKeyPreview appends the hidden-key count', () => {
  const base = { hasApiKey: true, apiKeyPreview: 'sk-...a1b2' };

  assert.equal(formatCustomChannelKeyPreview({ ...base, keyCount: 1 }), 'sk-...a1b2');
  assert.equal(formatCustomChannelKeyPreview({ ...base, keyCount: 3 }), 'sk-...a1b2 (+2)');
  assert.equal(
    formatCustomChannelKeyPreview({ hasApiKey: false, apiKeyPreview: '', keyCount: 2 }),
    '',
  );
  assert.equal(
    formatCustomChannelKeyPreview({ hasApiKey: true, apiKeyPreview: '  ', keyCount: 2 }),
    '',
  );
});

test('schedule strategy labels map every strategy to its literal i18n key', () => {
  const identityTranslation = ((key: string) => key) as unknown as TFunction;
  const expectedKey: Record<ChannelScheduleStrategy, string> = {
    sticky: 'plugins.accounts.strategy.key.sticky',
    random: 'plugins.accounts.strategy.key.random',
    round_robin: 'plugins.accounts.strategy.key.roundRobin',
    round_robin_on_success: 'plugins.accounts.strategy.key.roundRobinOnSuccess',
    priority: 'plugins.accounts.strategy.key.priority',
    fixed: 'plugins.accounts.strategy.key.fixed',
  };
  const expectedShortKey: Record<ChannelScheduleStrategy, string> = {
    sticky: 'plugins.accounts.strategy.short.sticky',
    random: 'plugins.accounts.strategy.short.random',
    round_robin: 'plugins.accounts.strategy.short.roundRobin',
    round_robin_on_success: 'plugins.accounts.strategy.short.roundRobinOnSuccess',
    priority: 'plugins.accounts.strategy.short.priority',
    fixed: 'plugins.accounts.strategy.short.fixed',
  };

  assert.deepEqual(CHANNEL_SCHEDULE_STRATEGIES, [
    'sticky',
    'random',
    'round_robin',
    'round_robin_on_success',
    'priority',
    'fixed',
  ]);
  for (const strategy of CHANNEL_SCHEDULE_STRATEGIES) {
    assert.equal(customChannelKeyStrategyLabel(identityTranslation, strategy), expectedKey[strategy]);
    assert.equal(
      pluginAccountStrategyLabel(identityTranslation, strategy),
      expectedKey[strategy].replace('.key.', '.account.'),
    );
    assert.equal(
      customChannelKeyStrategyShortLabel(identityTranslation, strategy),
      expectedShortKey[strategy],
    );
  }
});

test('parseCustomChannelApiKeys splits separators and drops duplicates', () => {
  assert.deepEqual(
    parseCustomChannelApiKeys(
      'sk-a, sk-b，sk-c\nsk-d;sk-e；sk-f\n\n sk-a ',
    ),
    ['sk-a', 'sk-b', 'sk-c', 'sk-d', 'sk-e', 'sk-f'],
  );
  assert.deepEqual(parseCustomChannelApiKeys('   '), []);
});

test('appendCustomChannelApiKeys keeps order and skips existing keys', () => {
  assert.deepEqual(
    appendCustomChannelApiKeys(['sk-a', 'sk-b'], [' sk-b ', 'sk-c', '', 'sk-d', 'sk-c']),
    ['sk-a', 'sk-b', 'sk-c', 'sk-d'],
  );
});

test('maskCustomChannelApiKey keeps a short prefix and suffix', () => {
  assert.equal(maskCustomChannelApiKey('sk-1234567890abcd'), 'sk-12****abcd');
  assert.equal(maskCustomChannelApiKey('short'), 'sh****');
  assert.equal(maskCustomChannelApiKey('   '), '');
});

test('API key helpers keep at least one enabled key', () => {
  const keys = ['sk-a', 'sk-b', 'sk-c'];

  assert.equal(countEnabledCustomChannelApiKeys(keys, ['sk-b']), 2);
  assert.equal(countEnabledCustomChannelApiKeys(keys, []), 3);
  assert.equal(canDisableCustomChannelApiKey(keys, ['sk-b'], 'sk-a'), true);
  assert.equal(canDisableCustomChannelApiKey(keys, ['sk-b', 'sk-c'], 'sk-a'), false);
  // Disabling an already-disabled key is a harmless no-op.
  assert.equal(canDisableCustomChannelApiKey(keys, ['sk-b'], 'sk-b'), true);

  assert.equal(canDeleteCustomChannelApiKeys(keys, ['sk-b'], ['sk-a']), true);
  // Only the disabled key would remain enabled-wise, so the guard blocks it.
  assert.equal(canDeleteCustomChannelApiKeys(keys, ['sk-b'], ['sk-a', 'sk-c']), false);
  assert.equal(canDeleteCustomChannelApiKeys(keys, ['sk-b'], keys), false);
  assert.equal(
    canDeleteCustomChannelApiKeys(keys, ['sk-b'], ['sk-b', 'sk-c']),
    true,
  );
});

test('parseBodyOverrideValue keeps JSON types and falls back to plain text', () => {
  assert.deepEqual(parseBodyOverrideValue('0.7'), { value: 0.7, isJson: true });
  assert.deepEqual(parseBodyOverrideValue('true'), { value: true, isJson: true });
  assert.deepEqual(parseBodyOverrideValue('null'), { value: null, isJson: true });
  assert.deepEqual(
    parseBodyOverrideValue('{"thinking":{"budget_tokens":1024}}'),
    { value: { thinking: { budget_tokens: 1024 } }, isJson: true },
  );
  assert.deepEqual(parseBodyOverrideValue('[1, 2]'), { value: [1, 2], isJson: true });
  assert.deepEqual(parseBodyOverrideValue('"hello"'), { value: 'hello', isJson: true });
  assert.deepEqual(parseBodyOverrideValue(' hello '), { value: 'hello', isJson: false });
  assert.deepEqual(parseBodyOverrideValue(''), { value: '', isJson: false });
});

test('isMeaningfulBodyOverride requires the inputs each operation uses', () => {
  const body = (patch: Partial<CustomBodyOverride>): CustomBodyOverride => ({
    op: 'set',
    path: '',
    value: undefined,
    from: '',
    to: '',
    ...patch,
  });

  assert.equal(isMeaningfulBodyOverride(body({ path: ' temperature ', value: 0.7 })), true);
  assert.equal(isMeaningfulBodyOverride(body({ path: '', value: 0.7 })), false);
  assert.equal(isMeaningfulBodyOverride(body({ op: 'delete', path: 'foo' })), true);
  assert.equal(isMeaningfulBodyOverride(body({ op: 'delete' })), false);
  assert.equal(isMeaningfulBodyOverride(body({ op: 'rename', from: 'a', to: 'b' })), true);
  assert.equal(isMeaningfulBodyOverride(body({ op: 'rename', from: 'a' })), false);
  assert.equal(
    isMeaningfulBodyOverride(body({
      op: 'array_insert',
      path: 'arr',
      index: 1,
      value: 'x',
    })),
    true,
  );
  assert.equal(
    isMeaningfulBodyOverride(body({
      op: 'array_remove',
      path: 'arr',
      match: { path: 'type', eq: 'text' },
    })),
    true,
  );
  assert.equal(
    isMeaningfulBodyOverride(body({
      op: 'array_remove',
      path: 'arr',
      match: { path: '', eq: 'text' },
    })),
    false,
  );
});

test('header override helpers trim, detect partial rows and sanitize', () => {
  const header = (patch: Partial<CustomHeaderOverride>): CustomHeaderOverride => ({
    op: 'set',
    name: '',
    value: '',
    from: '',
    to: '',
    ...patch,
  });

  assert.equal(
    isMeaningfulHeaderOverride(header({ name: 'Authorization', value: 'Bearer x' })),
    true,
  );
  assert.equal(isMeaningfulHeaderOverride(header({ name: 'X-Test' })), false);
  assert.equal(isMeaningfulHeaderOverride(header({ op: 'delete', name: 'X-Test' })), true);
  assert.equal(isMeaningfulHeaderOverride(header({ op: 'rename', from: 'A', to: 'B' })), true);
  assert.equal(isBlankHeaderOverride(header({})), true);
  assert.equal(isBlankHeaderOverride(header({ name: ' ' })), true);
  assert.equal(isBlankHeaderOverride(header({ name: 'X' })), false);

  assert.deepEqual(
    sanitizeHeaderOverrides([
      header({ name: ' Authorization ', value: ' Bearer x ' }),
      header({ op: 'delete' }),
      header({ op: 'copy', from: ' a ', to: ' b ' }),
    ]),
    [
      { op: 'set', name: 'Authorization', value: 'Bearer x', from: '', to: '' },
      { op: 'copy', name: '', value: '', from: 'a', to: 'b' },
    ],
  );
});

test('reasoning mapping validation dedupes case-insensitively and trims', () => {
  const rules: ReasoningEffortMappingRule[] = [{ from: 'high', to: 'medium' }];

  assert.equal(validateReasoningEffortMapping(rules, '', 'low'), 'fromRequired');
  assert.equal(validateReasoningEffortMapping(rules, 'low', ''), 'toRequired');
  assert.equal(validateReasoningEffortMapping(rules, 'HIGH', 'low'), 'duplicateFrom');
  assert.equal(validateReasoningEffortMapping(rules, 'low', 'medium'), null);

  assert.deepEqual(
    normalizeReasoningEffortMapping([
      { from: ' high ', to: ' medium ' },
      { from: 'HIGH', to: 'max' },
      { from: '', to: 'x' },
      { from: 'low', to: '' },
      { from: 'low', to: 'high' },
    ]),
    [
      { from: 'high', to: 'medium' },
      { from: 'low', to: 'high' },
    ],
  );
});

// ---- endpoint protocols and overrides --------------------------------------

const pluginModelFixture = (
  patch: Partial<PluginProviderModel> = {},
): PluginProviderModel => ({
  id: 'model',
  name: 'Model',
  npm: '',
  url: '',
  apiId: 'model',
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
  ...patch,
});

test('custom channel supported protocols merge primary and overrides in fixed order', () => {
  assert.deepEqual(
    resolveCustomChannelSupportedProtocols({
      protocol: 'gemini',
      endpoints: [
        { protocol: 'anthropic', baseUrl: '', path: '' },
        { protocol: 'gemini', baseUrl: '', path: '' },
      ],
    }),
    ['anthropic', 'gemini'],
  );

  assert.deepEqual(
    resolveCustomChannelSupportedProtocols({ protocol: 'openai-chat' }),
    ['openai-chat'],
  );

  assert.deepEqual(
    resolveCustomChannelSupportedProtocols(channelFixture({ protocol: 'anthropic' })),
    ['anthropic'],
  );
});

test('plugin provider protocols derive from npm, model npm and also lists', () => {
  const provider = pluginRowFixture({
    npm: '@ai-sdk/anthropic',
    models: [
      pluginModelFixture({
        id: 'model-a',
        npm: '@ai-sdk/openai, @ai-sdk/google',
        also: ['@ai-sdk/openrouter'],
      }),
      pluginModelFixture({
        id: 'model-b',
        npm: '@sdk/unknown; @ai-sdk/azure',
      }),
    ],
  });

  assert.deepEqual(
    resolvePluginProviderSupportedProtocols(provider),
    ['openai-chat', 'openai-responses', 'anthropic', 'gemini'],
  );

  assert.deepEqual(
    resolvePluginProviderSupportedProtocols(pluginRowFixture({
      npm: '@ai-sdk/openai-compatible',
      models: [],
    })),
    ['openai-chat'],
  );

  assert.deepEqual(
    resolvePluginProviderSupportedProtocols(pluginRowFixture({ npm: '', models: [] })),
    [],
  );
});

test('custom channel protocol catalog covers all 17 capability protocols', () => {
  const expected: CustomChannelProtocol[] = [
    'openai-chat',
    'openai-responses',
    'anthropic',
    'gemini',
    'openai-embeddings',
    'jina-embeddings',
    'gemini-embeddings',
    'jina-rerank',
    'typesafe-systemone',
    'openai-decisions',
    'openai-image-generation',
    'openai-image-edit',
    'openai-video',
    'seedance-video',
    'openai-audio-speech',
    'openai-audio-transcriptions',
    'openai-audio-translations',
  ];

  assert.deepEqual([...CUSTOM_CHANNEL_PROTOCOLS], expected);
  assert.equal(new Set(CUSTOM_CHANNEL_PROTOCOLS).size, 17);
  assert.deepEqual(
    [...CUSTOM_CHANNEL_CHAT_PROTOCOLS],
    ['openai-chat', 'openai-responses', 'anthropic', 'gemini'],
  );
  assert.deepEqual(
    CUSTOM_CHANNEL_PROTOCOL_GROUPS.map((group) => [group.id, group.protocols.length]),
    [
      ['chat', 4],
      ['embedding', 3],
      ['rerank', 1],
      ['decision', 2],
      ['image', 2],
      ['video', 2],
      ['audio', 3],
    ],
  );
  assert.deepEqual(
    CUSTOM_CHANNEL_PROTOCOL_GROUPS.flatMap((group) => [...group.protocols]),
    expected,
  );
  for (const protocol of expected) {
    assert.ok(CUSTOM_CHANNEL_PROTOCOL_NPM[protocol].length > 0);
    assert.ok(CUSTOM_CHANNEL_PROTOCOL_DEFAULT_PATHS[protocol].startsWith('/'));
  }
});

test('groupCustomChannelProtocols filters to the requested subset in group order', () => {
  assert.deepEqual(
    groupCustomChannelProtocols(['seedance-video', 'openai-chat', 'jina-embeddings']),
    [
      { id: 'chat', protocols: ['openai-chat'] },
      { id: 'embedding', protocols: ['jina-embeddings'] },
      { id: 'video', protocols: ['seedance-video'] },
    ],
  );
  assert.deepEqual(groupCustomChannelProtocols([]), []);
  assert.deepEqual(
    groupCustomChannelProtocols(CUSTOM_CHANNEL_PROTOCOLS),
    CUSTOM_CHANNEL_PROTOCOL_GROUPS.map((group) => ({
      id: group.id,
      protocols: [...group.protocols],
    })),
  );
});

test('default endpoint paths cover every custom channel protocol', () => {
  const expected: Record<CustomChannelProtocol, string> = {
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
  for (const [protocol, path] of Object.entries(expected)) {
    const typedProtocol = protocol as CustomChannelProtocol;
    assert.equal(CUSTOM_CHANNEL_PROTOCOL_DEFAULT_PATHS[typedProtocol], path);
    assert.equal(defaultEndpointPathForProtocol(typedProtocol), path);
  }
});

test('endpoint presets batch add missing protocols with blank overrides', () => {
  assert.deepEqual(
    CUSTOM_CHANNEL_ENDPOINT_PRESETS.map((preset) => preset.id),
    ['openai-multimodal', 'openai-rag', 'jina-suite', 'jev-decision', 'seedance-video'],
  );
  assert.deepEqual(
    CUSTOM_CHANNEL_ENDPOINT_PRESETS.find((preset) => preset.id === 'openai-multimodal')
      ?.protocols,
    [
      'openai-embeddings',
      'openai-image-generation',
      'openai-image-edit',
      'openai-audio-speech',
      'openai-audio-transcriptions',
      'openai-audio-translations',
      'openai-video',
    ],
  );
  assert.deepEqual(
    CUSTOM_CHANNEL_ENDPOINT_PRESETS.find((preset) => preset.id === 'openai-rag')?.protocols,
    ['openai-embeddings', 'jina-rerank'],
  );
  assert.deepEqual(
    CUSTOM_CHANNEL_ENDPOINT_PRESETS.find((preset) => preset.id === 'jina-suite')?.protocols,
    ['jina-embeddings', 'jina-rerank'],
  );
  assert.deepEqual(
    CUSTOM_CHANNEL_ENDPOINT_PRESETS.find((preset) => preset.id === 'jev-decision')?.protocols,
    ['typesafe-systemone', 'openai-decisions'],
  );
  assert.deepEqual(
    CUSTOM_CHANNEL_ENDPOINT_PRESETS.find((preset) => preset.id === 'seedance-video')?.protocols,
    ['seedance-video'],
  );

  const existing: CustomChannelEndpointOverride[] = [
    { protocol: 'openai-embeddings', baseUrl: 'https://api.example.com', path: '/embeddings' },
  ];
  const next = applyEndpointPreset(existing, [
    'openai-embeddings',
    'jina-rerank',
    'jina-rerank',
    'seedance-video',
  ]);
  assert.deepEqual(next, [
    existing[0],
    { protocol: 'jina-rerank', baseUrl: '', path: '' },
    { protocol: 'seedance-video', baseUrl: '', path: '' },
  ]);
  assert.equal(next[0], existing[0]);
  assert.equal(existing.length, 1);

  const unchanged = applyEndpointPreset(existing, ['openai-embeddings']);
  assert.deepEqual(unchanged, [existing[0]]);
  assert.notEqual(unchanged, existing);
});

test('endpoint badge summary collapses long strips into an overflow slot', () => {
  assert.equal(ENDPOINT_PROTOCOL_BADGE_LIMIT, 4);
  const four: CustomChannelProtocol[] = [
    'openai-chat',
    'openai-responses',
    'anthropic',
    'gemini',
  ];
  assert.deepEqual(summarizeEndpointProtocolBadges(four), {
    visible: four,
    hidden: [],
    overflowCount: 0,
    collapsed: false,
  });

  const five: CustomChannelProtocol[] = [...four, 'openai-embeddings'];
  assert.deepEqual(summarizeEndpointProtocolBadges(five), {
    visible: ['openai-chat', 'openai-responses', 'anthropic'],
    hidden: ['gemini', 'openai-embeddings'],
    overflowCount: 2,
    collapsed: true,
  });

  const seven: CustomChannelProtocol[] = [
    ...five,
    'jina-rerank',
    'seedance-video',
  ];
  assert.deepEqual(summarizeEndpointProtocolBadges(seven, 1), {
    visible: ['openai-chat'],
    hidden: seven.slice(1),
    overflowCount: 6,
    collapsed: true,
  });
  assert.deepEqual(summarizeEndpointProtocolBadges([]), {
    visible: [],
    hidden: [],
    overflowCount: 0,
    collapsed: false,
  });
});

test('custom channel supported protocols include non-chat capabilities', () => {
  assert.deepEqual(
    resolveCustomChannelSupportedProtocols({
      protocol: 'seedance-video',
      endpoints: [
        { protocol: 'jina-rerank', baseUrl: '', path: '' },
        { protocol: 'openai-embeddings', baseUrl: '', path: '' },
        { protocol: 'openai-chat', baseUrl: '', path: '' },
      ],
    }),
    ['openai-chat', 'openai-embeddings', 'jina-rerank', 'seedance-video'],
  );
  assert.deepEqual(
    resolveCustomChannelSupportedProtocols({
      protocol: 'jina-embeddings',
      endpoints: [],
    }),
    ['jina-embeddings'],
  );
});

test('endpoint override validation rejects duplicates, bad URLs and absolute paths', () => {
  const existing: Pick<CustomChannelEndpointOverride, 'protocol'>[] = [
    { protocol: 'anthropic' },
  ];

  assert.equal(
    validateCustomChannelEndpointOverride(existing, { protocol: '' }),
    'protocolRequired',
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, { protocol: 'anthropic' }),
    'duplicateProtocol',
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, { protocol: 'openai-chat' }),
    null,
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'openai-chat',
      baseUrl: 'api.example.com/v1',
    }),
    'invalidBaseUrl',
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'openai-chat',
      baseUrl: 'ftp://example.com',
    }),
    'invalidBaseUrl',
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'openai-chat',
      baseUrl: 'https://example.com/v1',
    }),
    null,
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'openai-chat',
      path: 'v1/chat',
    }),
    'invalidPath',
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'openai-chat',
      path: 'https://evil.example/v1',
    }),
    'invalidPath',
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'openai-chat',
      path: '//evil.example/v1',
    }),
    'invalidPath',
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'openai-chat',
      path: '/v1/chat/completions',
    }),
    null,
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'openai-chat',
      baseUrl: '   ',
      path: '   ',
    }),
    null,
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'anthropic',
      baseUrl: 'https://api.anthropic.com',
      path: '/v1/messages',
    }, 'anthropic'),
    null,
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'anthropic',
    }, 'gemini'),
    'duplicateProtocol',
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'seedance-video',
      path: '/api/v3/contents/generations/tasks',
    }),
    null,
  );
  assert.equal(
    validateCustomChannelEndpointOverride(existing, {
      protocol: 'openai-audio-translations',
      path: '/v1/audio/translations',
    }),
    null,
  );
});

test('endpoint removal is blocked only by enabled non-primary model protocols', () => {
  const modelProtocols: CustomChannelModelProtocol[] = [
    { model: 'model-a', protocols: ['anthropic'], enabled: true },
    { model: 'model-b', protocols: ['anthropic', 'gemini'], enabled: true },
    { model: 'model-c', protocols: ['anthropic'], enabled: false },
    { model: 'model-d', protocols: ['gemini'], enabled: true },
  ];

  assert.deepEqual(
    findBlockingModelProtocolsForEndpointRemoval('openai-chat', modelProtocols, 'anthropic'),
    ['model-a', 'model-b'],
  );
  assert.deepEqual(
    findBlockingModelProtocolsForEndpointRemoval('openai-chat', modelProtocols, 'gemini'),
    ['model-b', 'model-d'],
  );
  assert.deepEqual(
    findBlockingModelProtocolsForEndpointRemoval('anthropic', modelProtocols, 'anthropic'),
    [],
  );
  assert.deepEqual(
    findBlockingModelProtocolsForEndpointRemoval('openai-chat', undefined, 'anthropic'),
    [],
  );
});

test('detected endpoints merge only new supported protocols in fixed order', () => {
  const current: CustomChannelEndpointOverride[] = [
    { protocol: 'openai-responses', baseUrl: 'https://api.example.com', path: '/v1/responses' },
  ];
  const detected: DetectedCustomChannelEndpoint[] = [
    { protocol: 'gemini', supported: true, statusCode: 200, reason: 'supported' },
    { protocol: 'openai-chat', supported: true, statusCode: 200, reason: 'supported' },
    { protocol: 'anthropic', supported: false, statusCode: 404, reason: 'not_found' },
    { protocol: 'openai-responses', supported: true, statusCode: 200, reason: 'supported' },
  ];

  const merged = mergeDetectedChannelEndpoints('openai-responses', current, detected);

  assert.deepEqual(merged, [
    current[0],
    { protocol: 'openai-chat', baseUrl: '', path: '' },
    { protocol: 'gemini', baseUrl: '', path: '' },
  ]);
  assert.equal(current.length, 1);
});

test('model protocol validation enforces model, uniqueness and endpoint availability', () => {
  const existing: CustomChannelModelProtocol[] = [
    { model: 'gpt-4o', protocols: ['openai-chat'], enabled: true },
  ];
  const effective = ['openai-chat', 'openai-responses', 'anthropic'] as const;

  assert.equal(
    validateCustomChannelModelProtocol(existing, effective, {
      model: '',
      protocols: ['openai-chat'],
    }),
    'modelRequired',
  );
  assert.equal(
    validateCustomChannelModelProtocol(existing, effective, {
      model: 'gpt-4o',
      protocols: ['openai-chat'],
    }),
    'duplicateModel',
  );
  assert.equal(
    validateCustomChannelModelProtocol(existing, effective, {
      model: ' gpt-4o ',
      protocols: ['openai-chat'],
    }),
    'duplicateModel',
  );
  assert.equal(
    validateCustomChannelModelProtocol(existing, effective, {
      model: 'gpt-4o',
      protocols: ['anthropic'],
    }, 'gpt-4o'),
    null,
  );
  assert.equal(
    validateCustomChannelModelProtocol(existing, effective, {
      model: 'claude',
      protocols: [],
    }),
    'protocolsRequired',
  );
  assert.equal(
    validateCustomChannelModelProtocol(existing, effective, {
      model: 'claude',
      protocols: ['gemini'],
    }),
    'protocolUnavailable',
  );
  assert.equal(
    validateCustomChannelModelProtocol(existing, effective, {
      model: 'claude',
      protocols: ['anthropic', 'openai-chat'],
    }),
    null,
  );

  const multimodal: CustomChannelProtocol[] = [
    'jina-embeddings',
    'jina-rerank',
    'typesafe-systemone',
    'openai-decisions',
    'seedance-video',
    'openai-audio-speech',
  ];
  assert.equal(
    validateCustomChannelModelProtocol(existing, multimodal, {
      model: 'embed-model',
      protocols: ['jina-embeddings', 'jina-rerank'],
    }),
    null,
  );
  assert.equal(
    validateCustomChannelModelProtocol(existing, multimodal, {
      model: 'decision-model',
      protocols: ['typesafe-systemone', 'openai-decisions'],
    }),
    null,
  );
  assert.equal(
    validateCustomChannelModelProtocol(existing, multimodal, {
      model: 'video-model',
      protocols: ['openai-video'],
    }),
    'protocolUnavailable',
  );
});

// ---- channel status, model aggregation and table layout --------------------

test('getChannelRowStatus buckets custom and plugin rows and counts them', () => {
  const rows = [
    channelRow({ channel: channelFixture({ id: 'custom-on', enabled: true }) }),
    channelRow({ channel: channelFixture({ id: 'custom-off', enabled: false }) }),
    channelRow({ provider: { id: 'plugin-on' }, accountCount: 2 }),
    channelRow({ provider: { id: 'plugin-empty' }, accountCount: 0 }),
  ];

  assert.equal(getChannelRowStatus(rows[0]), 'active');
  assert.equal(getChannelRowStatus(rows[1]), 'disabled');
  assert.equal(getChannelRowStatus(rows[2]), 'active');
  assert.equal(getChannelRowStatus(rows[3]), 'unsigned');
  assert.deepEqual(collectChannelStatusCounts(rows), {
    active: 2,
    disabled: 1,
    unsigned: 1,
  });
  assert.deepEqual(collectChannelStatusCounts([]), {
    active: 0,
    disabled: 0,
    unsigned: 0,
  });
});

test('collectChannelModelOptions aggregates models per channel and builds alias search text', () => {
  const rows = [
    channelRow({
      provider: {
        id: 'p-1',
        models: [
          pluginModelFixture({ id: 'gpt-4o', name: 'GPT 4o', apiId: 'openai/gpt-4o' }),
          pluginModelFixture({ id: ' gpt-4o ', name: 'Duplicate alias', apiId: 'dup/gpt-4o' }),
          pluginModelFixture({ id: 'claude-3', name: 'Claude 3', apiId: 'claude-3' }),
          pluginModelFixture({ id: '   ', name: 'Blank', apiId: 'blank' }),
        ],
      },
      accountCount: 1,
    }),
    channelRow({
      channel: channelFixture({
        models: [
          { id: 'claude-3', name: 'Claude 别名', apiId: 'anthropic/claude-3' },
          { id: 'deepseek-chat', name: 'DeepSeek Chat', apiId: 'deepseek-chat' },
        ],
      }),
    }),
  ];

  const options = collectChannelModelOptions(rows);
  assert.deepEqual(options.map((option) => option.id), [
    'claude-3',
    'deepseek-chat',
    'gpt-4o',
  ]);
  assert.deepEqual(options.map((option) => option.label), [
    'claude-3',
    'deepseek-chat',
    'gpt-4o',
  ]);
  assert.deepEqual(options.map((option) => option.count), [2, 1, 1]);

  const claude = options.find((option) => option.id === 'claude-3');
  for (const token of ['claude-3', 'Claude 3', 'Claude 别名', 'anthropic/claude-3']) {
    assert.equal(claude?.searchText.includes(token), true, `missing ${token}`);
  }
  const gpt = options.find((option) => option.id === 'gpt-4o');
  for (const token of [
    'gpt-4o',
    'GPT 4o',
    'openai/gpt-4o',
    'Duplicate alias',
    'dup/gpt-4o',
  ]) {
    assert.equal(gpt?.searchText.includes(token), true, `missing ${token}`);
  }
  // The repeated id in one channel adds its alias text but counts the channel once.
  assert.equal(gpt?.searchText.split(' ').filter((token) => token === 'gpt-4o').length, 1);
  assert.equal(claude?.searchText.split(' ').filter((token) => token === 'claude-3').length, 1);

  const ordered = collectChannelModelOptions([
    channelRow({
      provider: {
        id: 'p-order',
        models: [
          pluginModelFixture({ id: 'zeta' }),
          pluginModelFixture({ id: 'Alpha' }),
        ],
      },
      accountCount: 1,
    }),
  ]);
  assert.deepEqual(ordered.map((option) => option.id), ['Alpha', 'zeta']);
  assert.deepEqual(collectChannelModelOptions([]), []);
});

const statusAndModelRows = (): ChannelListRow[] => [
  channelRow({
    channel: channelFixture({
      id: 'custom-active',
      enabled: true,
      tags: ['生产'],
      models: [{ id: 'shared-model', name: 'Shared', apiId: 'upstream/shared' }],
    }),
  }),
  channelRow({
    channel: channelFixture({
      id: 'custom-disabled',
      enabled: false,
      tags: ['备用'],
      models: [{ id: 'disabled-model', name: 'Disabled', apiId: 'disabled-model' }],
    }),
  }),
  channelRow({
    provider: {
      id: 'plugin-active',
      tags: ['生产'],
      models: [pluginModelFixture({ id: 'shared-model', name: 'Shared', apiId: 'upstream/shared' })],
    },
    accountCount: 2,
  }),
  channelRow({
    provider: {
      id: 'plugin-unsigned',
      tags: ['备用'],
      models: [pluginModelFixture({ id: 'unsigned-model', name: 'Unsigned', apiId: 'unsigned-model' })],
    },
    accountCount: 0,
  }),
];

test('filterChannelRows supports multi-select statuses and reveals unsigned plugins', () => {
  const rows = statusAndModelRows();

  assert.deepEqual(
    filterChannelRows(rows, { statuses: ['unsigned'] }).map((row) => row.provider.id),
    ['plugin-unsigned'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { statuses: ['active'] }).map((row) => row.provider.id),
    ['custom-active', 'plugin-active'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { statuses: ['active'], showEmptyPlugins: true })
      .map((row) => row.provider.id),
    ['custom-active', 'plugin-active'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { statuses: ['disabled', 'unsigned'] })
      .map((row) => row.provider.id),
    ['custom-disabled', 'plugin-unsigned'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { statuses: ['active', 'unsigned'] })
      .map((row) => row.provider.id),
    ['custom-active', 'plugin-active', 'plugin-unsigned'],
  );
  // No status selection keeps the old empty-plugin gate.
  assert.deepEqual(
    filterChannelRows(rows, { statuses: [] }).map((row) => row.provider.id),
    ['custom-active', 'custom-disabled', 'plugin-active'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { statuses: ['unsigned'], source: 'custom' }),
    [],
  );
});

test('filterChannelRows matches a single model by id or upstream alias', () => {
  const rows = statusAndModelRows();

  assert.deepEqual(
    filterChannelRows(rows, { model: 'shared-model' }).map((row) => row.provider.id),
    ['custom-active', 'plugin-active'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { model: 'upstream/shared' }).map((row) => row.provider.id),
    ['custom-active', 'plugin-active'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { model: '  upstream/shared  ' }).map((row) => row.provider.id),
    ['custom-active', 'plugin-active'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { model: 'disabled-model' }).map((row) => row.provider.id),
    ['custom-disabled'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { model: 'unsigned-model' }).map((row) => row.provider.id),
    [],
  );
  assert.deepEqual(
    filterChannelRows(rows, { model: 'unsigned-model', statuses: ['unsigned'] })
      .map((row) => row.provider.id),
    ['plugin-unsigned'],
  );
  assert.deepEqual(filterChannelRows(rows, { model: 'missing-model' }), []);
});

test('filterChannelRows combines status, tag, model, source and search filters', () => {
  const rows = statusAndModelRows();

  assert.deepEqual(
    filterChannelRows(rows, {
      source: 'custom',
      statuses: ['active'],
      tag: '生产',
      model: 'shared-model',
    }).map((row) => row.provider.id),
    ['custom-active'],
  );
  assert.deepEqual(
    filterChannelRows(rows, {
      statuses: ['disabled', 'unsigned'],
      tag: '备用',
    }).map((row) => row.provider.id),
    ['custom-disabled', 'plugin-unsigned'],
  );
  assert.deepEqual(
    filterChannelRows(rows, { statuses: ['unsigned'], tag: '生产' }),
    [],
  );
  assert.deepEqual(
    filterChannelRows(rows, {
      statuses: ['active', 'unsigned'],
      model: 'upstream/shared',
      search: 'plugin-active',
    }).map((row) => row.provider.id),
    ['plugin-active'],
  );
});

test('normalizeChannelColumnVisibility restores booleans and defaults the rest', () => {
  assert.deepEqual(
    CHANNEL_OPTIONAL_COLUMNS,
    ['source', 'tags', 'endpoints', 'account', 'quota', 'proxy', 'status'],
  );
  assert.deepEqual(
    normalizeChannelColumnVisibility(null),
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
  );
  assert.deepEqual(
    normalizeChannelColumnVisibility('garbage'),
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
  );
  assert.deepEqual(
    normalizeChannelColumnVisibility([false]),
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
  );
  assert.deepEqual(
    normalizeChannelColumnVisibility({}),
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
  );
  assert.deepEqual(
    normalizeChannelColumnVisibility({
      source: false,
      tags: true,
      endpoints: 'no',
      account: false,
      quota: false,
      status: 0,
      extra: false,
    }),
    {
      source: false,
      tags: true,
      endpoints: true,
      account: false,
      quota: false,
      proxy: true,
      status: true,
    },
  );
  // Older localStorage payloads predate the proxy column; it must default on.
  assert.deepEqual(
    normalizeChannelColumnVisibility({
      source: false,
      tags: false,
      endpoints: false,
      account: false,
      quota: false,
      status: false,
    }),
    {
      source: false,
      tags: false,
      endpoints: false,
      account: false,
      quota: false,
      proxy: true,
      status: false,
    },
  );
  assert.equal(normalizeChannelColumnVisibility({ proxy: false }).proxy, false);
  assert.equal(normalizeChannelColumnVisibility({ proxy: 'no' }).proxy, true);
  assert.deepEqual(DEFAULT_CHANNEL_COLUMN_VISIBILITY, {
    source: true,
    tags: true,
    endpoints: true,
    account: true,
    quota: true,
    proxy: true,
    status: true,
  });
});

test('buildChannelTableGridLayout derives tracks and minWidth from visible columns', () => {
  const allVisible = buildChannelTableGridLayout(DEFAULT_CHANNEL_COLUMN_VISIBILITY, false);
  assert.equal(
    allVisible.gridTemplateColumns,
    'minmax(200px, 1.8fr) 68px minmax(124px, 1.05fr) 120px minmax(144px, 1.15fr) minmax(132px, 1fr) minmax(132px, 1fr) 68px minmax(196px, auto)',
  );
  assert.equal(allVisible.minWidth, 1292);

  const bulk = buildChannelTableGridLayout(DEFAULT_CHANNEL_COLUMN_VISIBILITY, true);
  assert.equal(
    bulk.gridTemplateColumns,
    '28px minmax(200px, 1.8fr) 68px minmax(124px, 1.05fr) 120px minmax(144px, 1.15fr) minmax(132px, 1fr) minmax(132px, 1fr) 68px minmax(196px, auto)',
  );
  assert.equal(bulk.minWidth, 1292 + 28 + 10);

  const compact = buildChannelTableGridLayout({
    source: false,
    tags: false,
    endpoints: false,
    account: false,
    quota: false,
    proxy: false,
    status: false,
  }, false);
  assert.equal(
    compact.gridTemplateColumns,
    'minmax(200px, 1.8fr) minmax(196px, auto)',
  );
  assert.equal(compact.minWidth, 200 + 196 + 28 + 10);

  const partial = buildChannelTableGridLayout({
    source: false,
    tags: true,
    endpoints: false,
    account: true,
    quota: false,
    proxy: true,
    status: false,
  }, false);
  assert.equal(
    partial.gridTemplateColumns,
    'minmax(200px, 1.8fr) minmax(124px, 1.05fr) minmax(144px, 1.15fr) minmax(132px, 1fr) minmax(196px, auto)',
  );
  assert.equal(partial.minWidth, 200 + 124 + 144 + 132 + 196 + 28 + 40);
  assert.ok(partial.minWidth < allVisible.minWidth);

  const withoutQuota = buildChannelTableGridLayout({
    ...DEFAULT_CHANNEL_COLUMN_VISIBILITY,
    quota: false,
  }, false);
  assert.equal(
    withoutQuota.gridTemplateColumns,
    'minmax(200px, 1.8fr) 68px minmax(124px, 1.05fr) 120px minmax(144px, 1.15fr) minmax(132px, 1fr) 68px minmax(196px, auto)',
  );
  assert.equal(withoutQuota.minWidth, 1150);
  assert.equal(allVisible.minWidth - withoutQuota.minWidth, 132 + 10);

  const withoutProxy = buildChannelTableGridLayout({
    ...DEFAULT_CHANNEL_COLUMN_VISIBILITY,
    proxy: false,
  }, false);
  assert.equal(
    withoutProxy.gridTemplateColumns,
    'minmax(200px, 1.8fr) 68px minmax(124px, 1.05fr) 120px minmax(144px, 1.15fr) minmax(132px, 1fr) 68px minmax(196px, auto)',
  );
  assert.equal(withoutProxy.minWidth, 1150);
  assert.equal(allVisible.minWidth - withoutProxy.minWidth, 132 + 10);

  const malformed = buildChannelTableGridLayout(
    { tags: 'no' } as unknown as ChannelColumnVisibility,
    false,
  );
  assert.equal(malformed.gridTemplateColumns, allVisible.gridTemplateColumns);
  assert.equal(malformed.minWidth, allVisible.minWidth);

  // Drag handle column prepends a 28px track and is mutually exclusive with
  // the bulk checkbox column (bulk mode wins).
  const withDrag = buildChannelTableGridLayout(
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
    false,
    true,
  );
  assert.equal(
    withDrag.gridTemplateColumns,
    `28px ${allVisible.gridTemplateColumns}`,
  );
  assert.equal(withDrag.minWidth, allVisible.minWidth + 28 + 10);

  const bulkWithDrag = buildChannelTableGridLayout(
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
    true,
    true,
  );
  assert.equal(bulkWithDrag.gridTemplateColumns, bulk.gridTemplateColumns);
  assert.equal(bulkWithDrag.minWidth, bulk.minWidth);

  const compactWithDrag = buildChannelTableGridLayout({
    source: false,
    tags: false,
    endpoints: false,
    account: false,
    quota: false,
    proxy: false,
    status: false,
  }, false, true);
  assert.equal(
    compactWithDrag.gridTemplateColumns,
    '28px minmax(200px, 1.8fr) minmax(196px, auto)',
  );
  assert.equal(compactWithDrag.minWidth, 200 + 196 + 28 + 10 + 28 + 10);
});

test('buildChannelTableGridLayout applies and clamps custom column widths', () => {
  assert.deepEqual(
    Object.fromEntries(
      Object.entries(CHANNEL_TABLE_COLUMN_SPECS).map(([key, spec]) => [key, spec.minWidth]),
    ),
    {
      channel: 110,
      source: 48,
      tags: 64,
      endpoints: 56,
      account: 80,
      quota: 72,
      proxy: 72,
      status: 48,
      actions: 84,
    },
  );

  const defaults = buildChannelTableGridLayout(DEFAULT_CHANNEL_COLUMN_VISIBILITY, false);
  assert.deepEqual(
    buildChannelTableGridLayout(DEFAULT_CHANNEL_COLUMN_VISIBILITY, false, false, {}),
    defaults,
  );
  // Default (uncustomized) minWidth keeps the original baseline.
  assert.equal(defaults.minWidth, 1292);

  const customized = buildChannelTableGridLayout(
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
    false,
    false,
    { channel: 320, source: 10, tags: 200.4, actions: 500 },
  );
  assert.equal(
    customized.gridTemplateColumns,
    '320px 48px 200px 120px minmax(144px, 1.15fr) minmax(132px, 1fr) minmax(132px, 1fr) 68px 500px',
  );
  assert.equal(
    customized.minWidth,
    320 + 48 + 200 + 120 + 144 + 132 + 132 + 68 + 500 + 28 + 8 * 10,
  );

  const clampedToMax = buildChannelTableGridLayout(
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
    false,
    false,
    { channel: 9999 },
  );
  assert.equal(
    clampedToMax.gridTemplateColumns,
    '1200px 68px minmax(124px, 1.05fr) 120px minmax(144px, 1.15fr) minmax(132px, 1fr) minmax(132px, 1fr) 68px minmax(196px, auto)',
  );
  assert.equal(
    clampedToMax.minWidth,
    1200 + 68 + 124 + 120 + 144 + 132 + 132 + 68 + 196 + 28 + 8 * 10,
  );
});

test('buildChannelTableGridLayout shrinks fixed and action columns down to their drag lower bounds', () => {
  const defaults = buildChannelTableGridLayout(DEFAULT_CHANNEL_COLUMN_VISIBILITY, false);
  const shrunk = buildChannelTableGridLayout(
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
    false,
    false,
    { channel: 110, source: 48, status: 48, actions: 84 },
  );
  assert.equal(
    shrunk.gridTemplateColumns,
    '110px 48px minmax(124px, 1.05fr) 120px minmax(144px, 1.15fr) minmax(132px, 1fr) minmax(132px, 1fr) 48px 84px',
  );
  assert.equal(
    shrunk.minWidth,
    110 + 48 + 124 + 120 + 144 + 132 + 132 + 48 + 84 + 28 + 8 * 10,
  );
  assert.ok(shrunk.minWidth < defaults.minWidth);

  const belowLowerBound = buildChannelTableGridLayout(
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
    false,
    false,
    { channel: 10, source: 10, status: 10, actions: 10 },
  );
  assert.equal(belowLowerBound.gridTemplateColumns, shrunk.gridTemplateColumns);
  assert.equal(belowLowerBound.minWidth, shrunk.minWidth);
});

test('buildChannelTableGridLayout ignores widths of hidden and fixed utility columns', () => {
  const hiddenQuota = buildChannelTableGridLayout(
    { ...DEFAULT_CHANNEL_COLUMN_VISIBILITY, quota: false },
    false,
    false,
    { quota: 400, proxy: 200 },
  );
  assert.equal(
    hiddenQuota.gridTemplateColumns,
    'minmax(200px, 1.8fr) 68px minmax(124px, 1.05fr) 120px minmax(144px, 1.15fr) 200px 68px minmax(196px, auto)',
  );
  assert.equal(
    hiddenQuota.minWidth,
    200 + 68 + 124 + 120 + 144 + 200 + 68 + 196 + 28 + 7 * 10,
  );

  const bulkWithWidth = buildChannelTableGridLayout(
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
    true,
    false,
    { channel: 260 },
  );
  assert.equal(
    bulkWithWidth.gridTemplateColumns,
    '28px 260px 68px minmax(124px, 1.05fr) 120px minmax(144px, 1.15fr) minmax(132px, 1fr) minmax(132px, 1fr) 68px minmax(196px, auto)',
  );
  assert.equal(
    bulkWithWidth.minWidth,
    28 + 260 + 68 + 124 + 120 + 144 + 132 + 132 + 68 + 196 + 28 + 9 * 10,
  );

  const dragWithWidth = buildChannelTableGridLayout(
    DEFAULT_CHANNEL_COLUMN_VISIBILITY,
    false,
    true,
    { source: 150 },
  );
  assert.equal(
    dragWithWidth.gridTemplateColumns,
    '28px minmax(200px, 1.8fr) 150px minmax(124px, 1.05fr) 120px minmax(144px, 1.15fr) minmax(132px, 1fr) minmax(132px, 1fr) 68px minmax(196px, auto)',
  );
  assert.equal(
    dragWithWidth.minWidth,
    28 + 200 + 150 + 124 + 120 + 144 + 132 + 132 + 68 + 196 + 28 + 9 * 10,
  );
});

const quotaT = ((key: string, options?: Record<string, unknown>) => {
  if (!options) {
    return key;
  }
  const params = Object.entries(options)
    .map(([name, value]) => `${name}=${String(value)}`)
    .join(',');
  return `${key}(${params})`;
}) as unknown as TFunction;

const quotaItemFixture = (patch: Partial<ChannelQuotaItem>): ChannelQuotaItem => ({
  kind: 'balance',
  ...patch,
});

const quotaSnapshotFixture = (
  patch: Partial<ChannelKeyQuotaSnapshot> = {},
): ChannelKeyQuotaSnapshot => ({
  keyRef: '0123456789abcdef',
  keyPreview: 'sk-1...abcd',
  source: 'builtin',
  plan: null,
  items: [],
  ok: true,
  stale: false,
  error: null,
  updatedAt: '2026-01-01T00:00:00Z',
  lastAttemptAt: '2026-01-01T00:00:00Z',
  ...patch,
});

const quotaRecordFixture = (
  patch: Partial<ChannelQuotaRecord> = {},
): ChannelQuotaRecord => ({
  channelId: 'custom-deepseek',
  accountScope: false,
  entries: [],
  updatedAt: '2026-01-01T00:00:00Z',
  ...patch,
});

const usageWindowFixture = (
  patch: Partial<PluginUsageWindow> = {},
): PluginUsageWindow => ({
  name: '5h',
  used: 10,
  resetsAt: '',
  resetSecs: 0,
  display: '',
  amount: 0,
  limit: 0,
  unit: '',
  span: 0,
  model: '',
  models: [],
  notModels: [],
  family: '',
  pool: '',
  aside: false,
  runsOutAt: '',
  runsOut: 0,
  credits: false,
  balance: null,
  ...patch,
});

const pluginUsageFixture = (patch: Partial<PluginUsage> = {}): PluginUsage => ({
  plan: '',
  until: '',
  renew: '',
  balance: '',
  error: '',
  user: '',
  signIn: '',
  resets: null,
  windows: [],
  ...patch,
});

const pluginAccountFixture = (
  patch: Partial<PluginAccountSummary> = {},
): PluginAccountSummary => ({
  account: 'acct',
  provider: 'claude',
  authType: 'oauth',
  hasAccess: true,
  hasRefresh: true,
  hasKey: false,
  displayName: '主账号',
  enabled: true,
  sortIndex: 0,
  quota: null,
  ...patch,
});

test('quota formatting helpers mirror backend formatting rules', () => {
  assert.equal(formatChannelQuotaNumber(12), '12');
  assert.equal(formatChannelQuotaNumber(12.5), '12.5');
  assert.equal(formatChannelQuotaNumber(12.34567), '12.3457');
  assert.equal(formatChannelQuotaNumber(Number.NaN), '—');
  assert.equal(formatChannelQuotaPercent(42.5), '42.5%');
  assert.equal(formatChannelQuotaCurrency(1.5, 'USD'), '$1.50');
  assert.equal(formatChannelQuotaCurrency(12.3, 'cny'), '¥12.30');
  assert.equal(formatChannelQuotaCurrency(2, 'EUR'), '€2.00');
  assert.equal(formatChannelQuotaCurrency(2, 'GBP'), '£2.00');
  assert.equal(formatChannelQuotaCurrency(3.5, 'JPY'), '3.50 JPY');
  assert.equal(formatChannelQuotaCurrency(3.5, null), '3.50');
  assert.equal(formatChannelQuotaCurrency(Number.POSITIVE_INFINITY, 'USD'), '—');
});

test('quota item helpers prefer normalized display and validate windows', () => {
  assert.equal(
    formatChannelQuotaItemDisplay(quotaItemFixture({
      kind: 'window',
      label: '5h',
      percent: 42,
      display: '42% used',
    })),
    '42% used',
  );
  assert.equal(
    formatChannelQuotaItemDisplay(quotaItemFixture({
      kind: 'balance',
      remaining: 12.5,
      unit: 'USD',
    })),
    '$12.50',
  );
  assert.equal(
    formatChannelQuotaItemDisplay(quotaItemFixture({
      kind: 'window',
      percent: 37.5,
    })),
    '37.5%',
  );
  assert.equal(
    formatChannelQuotaItemDisplay(quotaItemFixture({
      kind: 'window',
      used: 1,
      total: 4,
    })),
    '25%',
  );
  assert.equal(
    formatChannelQuotaItemDisplay(quotaItemFixture({
      kind: 'text',
      display: 'expired',
    })),
    'expired',
  );
  assert.equal(
    formatChannelQuotaItemDisplay(quotaItemFixture({
      kind: 'balance',
      isValid: false,
      invalidMessage: 'malformed amount',
      display: '$1.00',
    })),
    'malformed amount',
  );
  assert.equal(
    formatChannelQuotaItemDisplay(quotaItemFixture({
      kind: 'balance',
      isValid: false,
    })),
    '—',
  );

  assert.equal(
    getChannelQuotaItemPercent(quotaItemFixture({ kind: 'window', percent: 55 })),
    55,
  );
  assert.equal(
    getChannelQuotaItemPercent(quotaItemFixture({ kind: 'window', percent: 140 })),
    100,
  );
  assert.equal(
    getChannelQuotaItemPercent(quotaItemFixture({ kind: 'window', used: 3, total: 4 })),
    75,
  );
  assert.equal(
    getChannelQuotaItemPercent(quotaItemFixture({ kind: 'window', isValid: false, percent: 90 })),
    null,
  );
  assert.equal(
    getChannelQuotaItemPercent(quotaItemFixture({ kind: 'balance', remaining: 10 })),
    null,
  );
});

test('formatChannelQuotaKeyPreview mirrors backend preview truncation', () => {
  assert.equal(formatChannelQuotaKeyPreview('sk-1234567890ab'), 'sk-1...90ab');
  assert.equal(formatChannelQuotaKeyPreview('short'), '••••');
  assert.equal(formatChannelQuotaKeyPreview('12345678'), '••••');
  assert.equal(formatChannelQuotaKeyPreview('123456789'), '1234...6789');
  assert.equal(formatChannelQuotaKeyPreview('  sk-live-a1b2  '), 'sk-l...a1b2');
});

test('computeChannelKeyRef matches the backend SHA-256 prefix', async () => {
  assert.equal(await computeChannelKeyRef('abc'), 'ba7816bf8f01cfea');
  assert.equal(await computeChannelKeyRef('sk-live-a1b2'), '09a1a54f694aebd3');
});

test('matchChannelQuotaEntryForKey prefers keyRef and falls back to preview', () => {
  const byRef = quotaSnapshotFixture({
    keyRef: 'abcdef0123456789',
    keyPreview: 'sk-a...1111',
    plan: 'matched-ref',
  });
  const byPreview = quotaSnapshotFixture({
    keyRef: 'ffffffffffffffff',
    keyPreview: 'sk-b...2222',
    plan: 'matched-preview',
  });
  const map = new Map([['sk-aaaa1111', 'abcdef0123456789']]);
  assert.equal(
    matchChannelQuotaEntryForKey('sk-aaaa1111', map, [byPreview, byRef])?.plan,
    'matched-ref',
  );
  assert.equal(
    matchChannelQuotaEntryForKey('sk-bbbb2222', map, [byPreview, byRef])?.plan,
    'matched-preview',
  );
  assert.equal(
    matchChannelQuotaEntryForKey('sk-cccc3333', map, [byPreview, byRef]),
    null,
  );
});

test('summarizeChannelQuotaSnapshot handles balance, windows, stale and errors', () => {
  const balance = summarizeChannelQuotaSnapshot(
    quotaSnapshotFixture({
      plan: 'Pro',
      items: [
        quotaItemFixture({
          kind: 'balance',
          label: '余额',
          remaining: 12,
          unit: 'USD',
          display: '$12.00',
        }),
      ],
    }),
    quotaT,
  );
  assert.equal(balance.level, 'normal');
  assert.equal(balance.primaryText, '$12.00');
  assert.equal(balance.secondaryText, '');
  assert.ok(balance.tooltipLines.some((line) => line.includes('sk-1...abcd')));
  assert.ok(balance.tooltipLines.includes('plugins.accounts.quota.planLine(plan=Pro)'));

  const warning = summarizeChannelQuotaSnapshot(
    quotaSnapshotFixture({
      items: [
        quotaItemFixture({ kind: 'window', label: '5h', percent: 75, display: '75%' }),
      ],
    }),
    quotaT,
  );
  assert.equal(warning.level, 'warning');
  assert.equal(warning.primaryText, '5h 75%');

  const balanceWithErrorWindow = summarizeChannelQuotaSnapshot(
    quotaSnapshotFixture({
      items: [
        quotaItemFixture({ kind: 'balance', display: '$4.00' }),
        quotaItemFixture({ kind: 'window', label: '7d', percent: 95 }),
      ],
    }),
    quotaT,
  );
  assert.equal(balanceWithErrorWindow.level, 'error');
  assert.equal(balanceWithErrorWindow.primaryText, '$4.00');

  const stale = summarizeChannelQuotaSnapshot(
    quotaSnapshotFixture({
      stale: true,
      error: 'timeout',
      items: [quotaItemFixture({ kind: 'balance', display: '$9.00' })],
    }),
    quotaT,
  );
  assert.equal(stale.level, 'warning');
  assert.equal(stale.stale, true);
  assert.equal(stale.primaryText, '$9.00');
  assert.equal(stale.secondaryText, 'plugins.accounts.quota.stale');
  assert.ok(stale.tooltipLines.includes(
    'plugins.accounts.quota.staleReason(error=timeout)',
  ));
  assert.ok(stale.tooltipLines.includes(
    'plugins.accounts.quota.staleUpdatedAt(time=2026-01-01T00:00:00Z)',
  ));

  const error = summarizeChannelQuotaSnapshot(
    quotaSnapshotFixture({
      ok: false,
      error: 'invalid token',
      items: [],
    }),
    quotaT,
  );
  assert.equal(error.level, 'error');
  assert.equal(error.primaryText, 'plugins.accounts.quota.errorShort');
  assert.ok(error.tooltipLines.includes(
    'plugins.accounts.quota.errorLine(error=invalid token)',
  ));

  const staleWithoutOldValue = summarizeChannelQuotaSnapshot(
    quotaSnapshotFixture({
      ok: false,
      stale: true,
      error: 'forbidden',
    }),
    quotaT,
  );
  assert.equal(staleWithoutOldValue.level, 'error');
  assert.equal(staleWithoutOldValue.primaryText, 'plugins.accounts.quota.errorShort');

  const invalidItem = summarizeChannelQuotaSnapshot(
    quotaSnapshotFixture({
      items: [
        quotaItemFixture({ kind: 'balance', display: '$5.00' }),
        quotaItemFixture({
          kind: 'balance',
          isValid: false,
          invalidMessage: 'bad number',
        }),
      ],
    }),
    quotaT,
  );
  assert.equal(invalidItem.level, 'warning');
  assert.equal(invalidItem.primaryText, '$5.00');
  assert.ok(invalidItem.tooltipLines.some((line) => line.includes('bad number')));
});

test('summarizeCustomChannelQuota handles single-key, account and multi-key records', () => {
  const empty = summarizeCustomChannelQuota(null, quotaT);
  assert.equal(empty.level, 'empty');
  assert.equal(empty.entryCount, 0);
  assert.equal(summarizeCustomChannelQuota(quotaRecordFixture(), quotaT).level, 'empty');

  const single = summarizeCustomChannelQuota(
    quotaRecordFixture({
      entries: [
        quotaSnapshotFixture({
          keyRef: 'aaaaaaaaaaaaaaaa',
          keyPreview: 'sk-a...1111',
          items: [quotaItemFixture({ kind: 'balance', display: '$18.00' })],
        }),
      ],
    }),
    quotaT,
  );
  assert.equal(single.level, 'normal');
  assert.equal(single.primaryText, '$18.00');
  assert.equal(single.secondaryText, '');
  assert.equal(single.entryCount, 1);

  const account = summarizeCustomChannelQuota(
    quotaRecordFixture({
      accountScope: true,
      entries: [
        quotaSnapshotFixture({
          keyRef: '__account__',
          keyPreview: '',
          items: [
            quotaItemFixture({ kind: 'window', label: '5h', percent: 40 }),
            quotaItemFixture({ kind: 'window', label: '7d', percent: 80 }),
          ],
        }),
      ],
    }),
    quotaT,
  );
  assert.equal(account.level, 'warning');
  assert.equal(account.primaryText, '7d 80%');
  assert.ok(account.tooltipLines[0].startsWith('plugins.accounts.quota.accountLabel'));
  assert.equal(account.secondaryText, '');

  const multi = summarizeCustomChannelQuota(
    quotaRecordFixture({
      entries: [
        quotaSnapshotFixture({
          keyRef: '1111111111111111',
          keyPreview: 'sk-a...1111',
          items: [
            quotaItemFixture({
              kind: 'balance',
              remaining: 10,
              unit: 'USD',
              display: '$10.00',
            }),
          ],
        }),
        quotaSnapshotFixture({
          keyRef: '2222222222222222',
          keyPreview: 'sk-b...2222',
          stale: true,
          error: 'network timeout',
          items: [
            quotaItemFixture({
              kind: 'balance',
              remaining: 5.5,
              unit: 'USD',
              display: '$5.50',
            }),
          ],
        }),
        quotaSnapshotFixture({
          keyRef: '3333333333333333',
          keyPreview: 'sk-c...3333',
          ok: false,
          error: 'unauthorized',
          items: [],
        }),
      ],
    }),
    quotaT,
  );
  assert.equal(multi.primaryText, '$15.50');
  assert.equal(
    multi.secondaryText,
    'plugins.accounts.quota.keyCount(count=3) · plugins.accounts.quota.abnormalCount(count=1) · plugins.accounts.quota.stale',
  );
  assert.equal(multi.level, 'warning');
  assert.equal(multi.stale, true);
  assert.equal(multi.entryCount, 3);
  assert.ok(multi.tooltipLines.some((line) => line.startsWith('sk-a...1111 · $10.00')));
  assert.ok(multi.tooltipLines.some((line) => line.startsWith('sk-b...2222 · $5.50')));
  assert.ok(multi.tooltipLines.some((line) => line.startsWith('sk-c...3333 · plugins.accounts.quota.errorShort')));
  assert.ok(multi.tooltipLines.some((line) => line.includes('network timeout')));
  assert.ok(multi.tooltipLines.some((line) => line.includes('unauthorized')));

  const mixedCurrencies = summarizeCustomChannelQuota(
    quotaRecordFixture({
      entries: [
        quotaSnapshotFixture({
          keyRef: '1111111111111111',
          items: [quotaItemFixture({ kind: 'balance', remaining: 10, unit: 'USD' })],
        }),
        quotaSnapshotFixture({
          keyRef: '2222222222222222',
          items: [quotaItemFixture({ kind: 'balance', remaining: 20, unit: 'CNY' })],
        }),
      ],
    }),
    quotaT,
  );
  assert.equal(mixedCurrencies.primaryText, '$10.00 · ¥20.00');
  assert.equal(mixedCurrencies.level, 'normal');

  const allFailed = summarizeCustomChannelQuota(
    quotaRecordFixture({
      entries: [
        quotaSnapshotFixture({ keyRef: '1111111111111111', ok: false, error: 'boom-1' }),
        quotaSnapshotFixture({ keyRef: '2222222222222222', ok: false, error: 'boom-2' }),
      ],
    }),
    quotaT,
  );
  assert.equal(allFailed.level, 'error');
  assert.equal(allFailed.primaryText, 'plugins.accounts.quota.errorShort');
  assert.equal(
    allFailed.secondaryText,
    'plugins.accounts.quota.keyCount(count=2) · plugins.accounts.quota.abnormalCount(count=2)',
  );

  const windowOnlyMulti = summarizeCustomChannelQuota(
    quotaRecordFixture({
      entries: [
        quotaSnapshotFixture({
          keyRef: '1111111111111111',
          items: [quotaItemFixture({ kind: 'window', label: '5h', percent: 30 })],
        }),
        quotaSnapshotFixture({
          keyRef: '2222222222222222',
          items: [quotaItemFixture({ kind: 'window', label: '7d', percent: 65 })],
        }),
      ],
    }),
    quotaT,
  );
  assert.equal(windowOnlyMulti.primaryText, '7d 65%');
  assert.equal(windowOnlyMulti.level, 'normal');
});

test('summarizePluginChannelQuota picks the tightest account and lists all accounts', () => {
  assert.equal(summarizePluginChannelQuota([], quotaT).level, 'empty');

  const balanceOnly = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'primary',
        displayName: '主账号',
        quota: pluginUsageFixture({ balance: '¥42.00', plan: 'Pro' }),
      }),
    ],
    quotaT,
  );
  assert.equal(balanceOnly.primaryText, '¥42.00');
  assert.equal(balanceOnly.level, 'normal');
  assert.ok(balanceOnly.tooltipLines.includes(
    'plugins.accounts.quota.balanceLabel: ¥42.00',
  ));

  const tightest = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'primary',
        displayName: '主账号',
        quota: pluginUsageFixture({
          windows: [
            usageWindowFixture({ name: '5h', used: 82 }),
            usageWindowFixture({ name: '7d', used: 15 }),
          ],
        }),
      }),
    ],
    quotaT,
  );
  assert.equal(tightest.primaryText, '5h 82%');
  assert.equal(tightest.level, 'warning');
  assert.ok(tightest.tooltipLines.includes('5h · 82%'));
  assert.ok(tightest.tooltipLines.includes('7d · 15%'));

  const multi = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'primary',
        displayName: '主账号',
        quota: pluginUsageFixture({
          windows: [usageWindowFixture({ name: '5h', used: 20 })],
        }),
      }),
      pluginAccountFixture({
        account: 'backup',
        displayName: '备用',
        quota: pluginUsageFixture({
          windows: [usageWindowFixture({ name: '5h', used: 78 })],
        }),
      }),
      pluginAccountFixture({
        account: 'idle',
        displayName: '未查询',
        quota: null,
      }),
    ],
    quotaT,
  );
  assert.equal(multi.primaryText, '5h 78%');
  assert.equal(multi.level, 'warning');
  assert.equal(multi.secondaryText, 'plugins.accounts.quota.accountCount(count=3)');
  assert.equal(multi.entryCount, 2);
  assert.ok(multi.tooltipLines.includes('主账号 · 5h 20%'));
  assert.ok(multi.tooltipLines.includes('备用 · 5h 78%'));
  assert.ok(multi.tooltipLines.includes(
    '未查询 · plugins.accounts.quota.notQueried',
  ));

  const errored = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'primary',
        displayName: '主账号',
        quota: pluginUsageFixture({
          error: 'token expired',
          windows: [],
        }),
      }),
      pluginAccountFixture({
        account: 'backup',
        displayName: '备用',
        quota: pluginUsageFixture({
          windows: [usageWindowFixture({ name: '5h', used: 10 })],
        }),
      }),
    ],
    quotaT,
  );
  assert.equal(errored.level, 'warning');
  assert.equal(errored.primaryText, '5h 10%');
  assert.equal(
    errored.secondaryText,
    'plugins.accounts.quota.accountCount(count=2) · plugins.accounts.quota.abnormalCount(count=1)',
  );
  assert.equal(errored.entryCount, 2);
  assert.ok(errored.tooltipLines.includes(
    'plugins.accounts.quota.errorLine(error=token expired)',
  ));

  const erroredBalanceMix = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'failed',
        displayName: '报错账号',
        quota: pluginUsageFixture({ error: 'timeout', balance: '$99.00' }),
      }),
      pluginAccountFixture({
        account: 'healthy',
        displayName: '正常账号',
        quota: pluginUsageFixture({ balance: '$10.00' }),
      }),
    ],
    quotaT,
  );
  assert.equal(erroredBalanceMix.level, 'warning');
  assert.equal(erroredBalanceMix.primaryText, '$10.00');
  assert.equal(
    erroredBalanceMix.secondaryText,
    'plugins.accounts.quota.accountCount(count=2) · plugins.accounts.quota.abnormalCount(count=1)',
  );
  assert.ok(erroredBalanceMix.tooltipLines.includes(
    'plugins.accounts.quota.errorLine(error=timeout)',
  ));

  const allErrored = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'primary',
        displayName: '主账号',
        quota: pluginUsageFixture({ error: 'token expired' }),
      }),
      pluginAccountFixture({
        account: 'backup',
        displayName: '备用',
        quota: pluginUsageFixture({ error: 'network failed' }),
      }),
    ],
    quotaT,
  );
  assert.equal(allErrored.level, 'error');
  assert.equal(allErrored.primaryText, 'plugins.accounts.quota.errorShort');
  assert.equal(allErrored.secondaryText, 'plugins.accounts.quota.accountCount(count=2)');
  assert.ok(allErrored.tooltipLines.includes(
    'plugins.accounts.quota.errorLine(error=token expired)',
  ));
  assert.ok(allErrored.tooltipLines.includes(
    'plugins.accounts.quota.errorLine(error=network failed)',
  ));

  const allEmpty = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'primary',
        quota: pluginUsageFixture({ plan: 'Pro' }),
      }),
    ],
    quotaT,
  );
  assert.equal(allEmpty.level, 'empty');
  assert.equal(allEmpty.primaryText, '');
  assert.ok(allEmpty.tooltipLines.includes('主账号 · plugins.accounts.quota.emptyShort'));
});

const pluginBalanceSummary = (balances: readonly string[]) => summarizePluginChannelQuota(
  balances.map((balance, index) => pluginAccountFixture({
    account: `acct-${index + 1}`,
    displayName: `账号 ${index + 1}`,
    quota: pluginUsageFixture({ balance }),
  })),
  quotaT,
);

test('summarizePluginChannelQuota sums top-level balances across modal-scope accounts', () => {
  const accounts = Array.from({ length: 6 }, (_, index) => pluginAccountFixture({
    account: `modelscope-${index + 1}`,
    displayName: `魔搭 ${index + 1}`,
    quota: pluginUsageFixture({
      balance: '250 魔粒',
      windows: [
        usageWindowFixture({
          name: '可用魔粒',
          used: 0,
          balance: 250,
          amount: 250,
          limit: 250,
          unit: '魔粒',
        }),
        usageWindowFixture({
          name: '今日发放',
          used: 0,
          balance: 250,
          amount: 250,
          limit: 250,
          unit: '魔粒',
        }),
        usageWindowFixture({
          name: '注册并登录',
          used: 0,
          balance: 200,
          amount: 200,
          limit: 200,
          unit: '魔粒',
        }),
        usageWindowFixture({
          name: '绑定阿里云账号',
          used: 0,
          balance: 50,
          amount: 50,
          limit: 50,
          unit: '魔粒',
        }),
      ],
    }),
  }));

  const summary = summarizePluginChannelQuota(accounts, quotaT);
  assert.equal(summary.level, 'normal');
  assert.equal(summary.primaryText, '1500 魔粒');
  assert.equal(summary.secondaryText, 'plugins.accounts.quota.accountCount(count=6)');
  assert.equal(summary.entryCount, 6);
  assert.ok(summary.tooltipLines.includes('魔搭 1 · 250 魔粒'));
  assert.ok(summary.tooltipLines.includes('魔搭 6 · 250 魔粒'));
});

test('summarizePluginChannelQuota keeps a single balance verbatim and sums grouped balances', () => {
  const singlePrecise = pluginBalanceSummary(['$5237.839116']);
  assert.equal(singlePrecise.primaryText, '$5237.839116');
  assert.equal(singlePrecise.level, 'normal');
  assert.equal(singlePrecise.secondaryText, '');

  assert.equal(pluginBalanceSummary(['$1,200.50', '$300.25']).primaryText, '$1500.75');
  assert.equal(pluginBalanceSummary(['¥10.1', '¥20.2']).primaryText, '¥30.3');
  assert.equal(pluginBalanceSummary(['-$12.50', '$20.00']).primaryText, '$7.5');
  assert.equal(pluginBalanceSummary(['$-12.50', '$20.00']).primaryText, '$7.5');
  assert.equal(pluginBalanceSummary(['-$30.00', '$17.50']).primaryText, '-$12.5');
  assert.equal(pluginBalanceSummary(['-250 魔粒', '300 魔粒']).primaryText, '50 魔粒');
  assert.equal(pluginBalanceSummary(['-100 魔粒', '50 魔粒']).primaryText, '-50 魔粒');
  assert.equal(pluginBalanceSummary(['US$10.00', 'US$5.50']).primaryText, 'US$15.5');
  assert.equal(pluginBalanceSummary(['10 USD', '20 usd']).primaryText, '30 USD');
});

test('summarizePluginChannelQuota joins distinct balance units with a middle dot', () => {
  const summary = pluginBalanceSummary(['250 魔粒', '$10.00', '250 魔粒']);
  assert.equal(summary.primaryText, '500 魔粒 · $10.00');
  assert.equal(summary.level, 'normal');
  assert.equal(summary.secondaryText, 'plugins.accounts.quota.accountCount(count=3)');
});

test('summarizePluginChannelQuota skips compound, abbreviated and unparseable balances', () => {
  const allUnparseable = pluginBalanceSummary(['250 / 500 魔粒', '1.5K tokens']);
  assert.equal(allUnparseable.primaryText, '250 / 500 魔粒');
  assert.equal(allUnparseable.level, 'normal');

  const mixedUnparseable = pluginBalanceSummary([
    '250 / 500 魔粒',
    '$10.00',
    '1.5K tokens',
  ]);
  assert.equal(mixedUnparseable.primaryText, '$10.00');

  assert.equal(pluginBalanceSummary(['1.5K tokens', '2M credits']).primaryText, '1.5K tokens');
  assert.equal(pluginBalanceSummary(['10万', '5万']).primaryText, '10万');
  assert.equal(pluginBalanceSummary(['10 credits', '20 credits']).primaryText, '30 credits');
});

test('summarizePluginChannelQuota scopes sums to enabled accounts with all-disabled fallback', () => {
  const mixed = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'enabled-a',
        displayName: '启用 A',
        enabled: true,
        quota: pluginUsageFixture({ balance: '$10.00' }),
      }),
      pluginAccountFixture({
        account: 'disabled-b',
        displayName: '停用 B',
        enabled: false,
        quota: pluginUsageFixture({ balance: '$5.00' }),
      }),
    ],
    quotaT,
  );
  assert.equal(mixed.primaryText, '$10.00');
  assert.equal(mixed.secondaryText, '');
  assert.equal(mixed.entryCount, 1);
  assert.ok(mixed.tooltipLines.includes('启用 A · $10.00'));
  assert.ok(mixed.tooltipLines.includes('停用 B · $5.00'));

  const twoEnabledWithDisabled = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'enabled-a',
        displayName: '启用 A',
        enabled: true,
        quota: pluginUsageFixture({ balance: '$10.00' }),
      }),
      pluginAccountFixture({
        account: 'enabled-b',
        displayName: '启用 B',
        enabled: true,
        quota: pluginUsageFixture({ balance: '$20.00' }),
      }),
      pluginAccountFixture({
        account: 'disabled-c',
        displayName: '停用 C',
        enabled: false,
        quota: pluginUsageFixture({ balance: '$100.00' }),
      }),
    ],
    quotaT,
  );
  assert.equal(twoEnabledWithDisabled.primaryText, '$30');
  assert.equal(
    twoEnabledWithDisabled.secondaryText,
    'plugins.accounts.quota.accountCount(count=2)',
  );
  assert.ok(twoEnabledWithDisabled.tooltipLines.includes('停用 C · $100.00'));

  const allDisabled = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'disabled-a',
        displayName: '停用 A',
        enabled: false,
        quota: pluginUsageFixture({ balance: '$10.00' }),
      }),
      pluginAccountFixture({
        account: 'disabled-b',
        displayName: '停用 B',
        enabled: false,
        quota: pluginUsageFixture({ balance: '$5.00' }),
      }),
    ],
    quotaT,
  );
  assert.equal(allDisabled.level, 'normal');
  assert.equal(allDisabled.primaryText, '$15');
  assert.equal(
    allDisabled.secondaryText,
    'plugins.accounts.quota.accountCount(count=2)',
  );
  assert.equal(allDisabled.entryCount, 2);
  assert.ok(allDisabled.tooltipLines.includes('停用 A · $10.00'));
  assert.ok(allDisabled.tooltipLines.includes('停用 B · $5.00'));
});

test('summarizePluginChannelQuota keeps unqueried null-quota accounts out of the sum', () => {
  const singleQueried = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'queried-a',
        displayName: '已查询 A',
        quota: pluginUsageFixture({ balance: '$10.00' }),
      }),
      pluginAccountFixture({
        account: 'idle',
        displayName: '未查询',
        quota: null,
      }),
    ],
    quotaT,
  );
  assert.equal(singleQueried.primaryText, '$10.00');
  assert.equal(singleQueried.level, 'normal');
  assert.equal(
    singleQueried.secondaryText,
    'plugins.accounts.quota.accountCount(count=2)',
  );
  assert.equal(singleQueried.entryCount, 1);
  assert.ok(singleQueried.tooltipLines.includes('已查询 A · $10.00'));
  assert.ok(singleQueried.tooltipLines.includes(
    '未查询 · plugins.accounts.quota.notQueried',
  ));

  const twoQueried = summarizePluginChannelQuota(
    [
      pluginAccountFixture({
        account: 'queried-a',
        displayName: '已查询 A',
        quota: pluginUsageFixture({ balance: '$10.00' }),
      }),
      pluginAccountFixture({
        account: 'queried-b',
        displayName: '已查询 B',
        quota: pluginUsageFixture({ balance: '$20.00' }),
      }),
      pluginAccountFixture({
        account: 'idle',
        displayName: '未查询',
        quota: null,
      }),
    ],
    quotaT,
  );
  assert.equal(twoQueried.primaryText, '$30');
  assert.equal(
    twoQueried.secondaryText,
    'plugins.accounts.quota.accountCount(count=3)',
  );
  assert.equal(twoQueried.entryCount, 2);
  assert.ok(twoQueried.tooltipLines.includes('已查询 B · $20.00'));
  assert.ok(twoQueried.tooltipLines.includes(
    '未查询 · plugins.accounts.quota.notQueried',
  ));
});
