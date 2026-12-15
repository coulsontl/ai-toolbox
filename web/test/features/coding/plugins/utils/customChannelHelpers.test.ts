/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { TFunction } from 'i18next';

import type {
  ChannelScheduleStrategy,
  CustomBodyOverride,
  CustomChannelEndpointOverride,
  CustomChannelModelProtocol,
  CustomChannelView,
  CustomHeaderOverride,
  DetectedCustomChannelEndpoint,
  PluginProviderModel,
  PluginProviderRow,
  ReasoningEffortMappingRule,
} from '../../../../../services/pluginsApi.ts';
import {
  appendCustomChannelApiKeys,
  buildChannelTableGridLayout,
  canDeleteCustomChannelApiKeys,
  canDisableCustomChannelApiKey,
  CHANNEL_OPTIONAL_COLUMNS,
  CHANNEL_SCHEDULE_STRATEGIES,
  collectAllChannelTags,
  collectChannelModelOptions,
  collectChannelStatusCounts,
  collectChannelTagCounts,
  collectPresetModelsForProtocol,
  computeChannelStats,
  computeCommonChannelTags,
  countEnabledCustomChannelApiKeys,
  customChannelKeyStrategyLabel,
  customChannelKeyStrategyShortLabel,
  customChannelModelAliasLabel,
  customChannelToProviderRow,
  DEFAULT_CHANNEL_COLUMN_VISIBILITY,
  defaultEndpointPathForProtocol,
  diffBulkChannelTags,
  filterChannelRows,
  filterCustomChannelModels,
  filterFetchedCustomChannelModels,
  findBlockingModelProtocolsForEndpointRemoval,
  formatCustomChannelKeyPreview,
  getChannelRowStatus,
  getChannelRowTags,
  getCustomChannelOrigin,
  isBlankHeaderOverride,
  isCustomChannelProvider,
  isMeaningfulBodyOverride,
  isMeaningfulHeaderOverride,
  maskCustomChannelApiKey,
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

test('default endpoint paths cover every custom channel protocol', () => {
  assert.equal(defaultEndpointPathForProtocol('openai-chat'), '/v1/chat/completions');
  assert.equal(defaultEndpointPathForProtocol('openai-responses'), '/v1/responses');
  assert.equal(defaultEndpointPathForProtocol('anthropic'), '/v1/messages');
  assert.equal(
    defaultEndpointPathForProtocol('gemini'),
    '/v1beta/models/{model}:generateContent',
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
    ['source', 'tags', 'endpoints', 'account', 'status'],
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
      status: 0,
      extra: false,
    }),
    {
      source: false,
      tags: true,
      endpoints: true,
      account: false,
      status: true,
    },
  );
  assert.deepEqual(DEFAULT_CHANNEL_COLUMN_VISIBILITY, {
    source: true,
    tags: true,
    endpoints: true,
    account: true,
    status: true,
  });
});

test('buildChannelTableGridLayout derives tracks and minWidth from visible columns', () => {
  const allVisible = buildChannelTableGridLayout(DEFAULT_CHANNEL_COLUMN_VISIBILITY, false);
  assert.equal(
    allVisible.gridTemplateColumns,
    'minmax(200px, 1.8fr) 68px minmax(124px, 1.05fr) 120px minmax(144px, 1.15fr) 68px minmax(196px, auto)',
  );
  assert.equal(allVisible.minWidth, 1008);

  const bulk = buildChannelTableGridLayout(DEFAULT_CHANNEL_COLUMN_VISIBILITY, true);
  assert.equal(
    bulk.gridTemplateColumns,
    '28px minmax(200px, 1.8fr) 68px minmax(124px, 1.05fr) 120px minmax(144px, 1.15fr) 68px minmax(196px, auto)',
  );
  assert.equal(bulk.minWidth, 1008 + 28 + 10);

  const compact = buildChannelTableGridLayout({
    source: false,
    tags: false,
    endpoints: false,
    account: false,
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
    status: false,
  }, false);
  assert.equal(
    partial.gridTemplateColumns,
    'minmax(200px, 1.8fr) minmax(124px, 1.05fr) minmax(144px, 1.15fr) minmax(196px, auto)',
  );
  assert.equal(partial.minWidth, 200 + 124 + 144 + 196 + 28 + 30);
  assert.ok(partial.minWidth < allVisible.minWidth);

  const malformed = buildChannelTableGridLayout(
    { tags: 'no' } as unknown as ChannelColumnVisibility,
    false,
  );
  assert.equal(malformed.gridTemplateColumns, allVisible.gridTemplateColumns);
  assert.equal(malformed.minWidth, allVisible.minWidth);
});
