/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { CustomChannelView, PluginProviderRow } from '../../../../../services/pluginsApi.ts';
import {
  CUSTOM_CHANNEL_PRESETS,
} from '../../../../../features/coding/plugins/utils/customChannelHelpers.ts';
import {
  filterAddChannelPickerItems,
  isPluginProviderLoginDisabled,
} from '../../../../../features/coding/plugins/utils/addChannelPickerHelpers.ts';

function makeProvider(
  id: string,
  overrides: Partial<PluginProviderRow> = {},
): PluginProviderRow {
  return {
    id,
    spec: `plugin:${id}`,
    kind: 'plugin',
    name: id,
    npm: '@test/pkg',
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
    models: [],
    ...overrides,
  };
}

function makeCustomChannel(
  id: string,
  overrides: Partial<CustomChannelView> = {},
): CustomChannelView {
  return {
    id,
    name: id,
    protocol: 'openai-chat',
    baseUrl: 'https://api.example.com/v1',
    hasApiKey: true,
    apiKeyPreview: 'sk-1...abcd',
    keyCount: 1,
    apiKeyPreviews: ['sk-1...abcd'],
    apiKeys: ['sk-1'],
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
    models: [],
    autoSyncModels: false,
    autoSyncModelPattern: '',
    enabled: true,
    remark: '',
    tags: [],
    referencedRouteCount: 0,
    createdAt: '',
    updatedAt: '',
    ...overrides,
  };
}

test('isPluginProviderLoginDisabled only locks single-account channels with an account', () => {
  assert.equal(isPluginProviderLoginDisabled({ single: true }, 0), false);
  assert.equal(isPluginProviderLoginDisabled({ single: true }, 1), true);
  assert.equal(isPluginProviderLoginDisabled({ single: false }, 3), false);
});

test('default presets hide blank and expose the 20 built-in API templates', () => {
  assert.equal(CUSTOM_CHANNEL_PRESETS.length, 21);
  const result = filterAddChannelPickerItems({
    providers: [],
    customChannels: [],
    accountCountByProvider: {},
  });
  assert.equal(result.filteredPresets.length, 20);
  assert.equal(result.counts.template, 20);
  assert.equal(result.counts.all, 20);
  assert.equal(result.filteredPresets.some((preset) => preset.id === 'blank'), false);
  assert.equal(result.filteredPresets.some((preset) => preset.id === 'xai'), true);
  assert.equal(result.filteredPresets.some((preset) => preset.id === 'newapi'), true);
  assert.equal(result.filteredPresets[0]?.id, 'newapi');
  assert.deepEqual(
    result.filteredPresets.find((preset) => preset.id === 'jina'),
    {
      id: 'jina',
      label: 'Jina AI',
      protocol: 'jina-embeddings',
      baseUrl: 'https://api.jina.ai/v1',
    },
  );
  assert.deepEqual(
    result.filteredPresets.find((preset) => preset.id === 'typesafe'),
    {
      id: 'typesafe',
      label: 'TypeSafe (Jev)',
      protocol: 'typesafe-systemone',
      baseUrl: '',
    },
  );
  assert.equal(
    result.filteredPresets.find((preset) => preset.id === 'minimax')?.baseUrl,
    'https://api.minimaxi.com/v1',
  );
  assert.deepEqual(
    result.filteredPresets.find((preset) => preset.id === 'openai'),
    {
      id: 'openai',
      label: 'OpenAI',
      protocol: 'openai-responses',
      baseUrl: 'https://api.openai.com/v1',
    },
  );
});

test('category selects visible sections while counts stay independent of category', () => {
  const input = {
    providers: [
      makeProvider('alpha', { name: 'Alpha' }),
      makeProvider('beta', { name: 'Beta' }),
    ],
    customChannels: [
      makeCustomChannel('custom-one', { name: 'One' }),
      makeCustomChannel('custom-two', { name: 'Two' }),
    ],
    accountCountByProvider: {},
  };
  const expectedCounts = { all: 24, plugin: 2, template: 20, existing: 2 };

  const all = filterAddChannelPickerItems({ ...input, category: 'all' });
  assert.equal(all.showPlugins, true);
  assert.equal(all.showTemplates, true);
  assert.equal(all.showExisting, true);
  assert.deepEqual(all.counts, expectedCounts);

  const pluginOnly = filterAddChannelPickerItems({ ...input, category: 'plugin' });
  assert.equal(pluginOnly.showPlugins, true);
  assert.equal(pluginOnly.showTemplates, false);
  assert.equal(pluginOnly.showExisting, false);
  assert.deepEqual(pluginOnly.counts, expectedCounts);
  assert.equal(pluginOnly.filteredPresets.length, 20);
  assert.equal(pluginOnly.filteredCustomChannels.length, 2);

  const templateOnly = filterAddChannelPickerItems({ ...input, category: 'template' });
  assert.equal(templateOnly.showPlugins, false);
  assert.equal(templateOnly.showTemplates, true);
  assert.equal(templateOnly.showExisting, false);
  assert.deepEqual(templateOnly.counts, expectedCounts);

  const existingOnly = filterAddChannelPickerItems({ ...input, category: 'existing' });
  assert.equal(existingOnly.showPlugins, false);
  assert.equal(existingOnly.showTemplates, false);
  assert.equal(existingOnly.showExisting, true);
  assert.deepEqual(existingOnly.counts, expectedCounts);
});

test('search filters each group case-insensitively across its own fields', () => {
  const providers = [
    makeProvider('p-name', { name: 'DeepSeek Official' }),
    makeProvider('hidden-provider', { name: 'Hidden' }),
    makeProvider('p-spec', { name: 'Spec Match', spec: 'plugin:special-spec' }),
    makeProvider('p-npm', { name: 'Npm Match', npm: '@ai-sdk/anthropic' }),
    makeProvider('p-other', { name: 'Other' }),
  ];
  const customChannels = [
    makeCustomChannel('c-name', { name: 'Team Gateway' }),
    makeCustomChannel('custom-xyz', { name: 'ById' }),
    makeCustomChannel('c-url', { baseUrl: 'https://relay.example.org/v1' }),
    makeCustomChannel('c-protocol', { protocol: 'anthropic' }),
    makeCustomChannel('c-tag', { tags: ['team-a', 'promo'] }),
    makeCustomChannel('c-other', { name: 'Other' }),
  ];
  const baseInput = {
    providers,
    customChannels,
    accountCountByProvider: {},
  };

  const deepseek = filterAddChannelPickerItems({ ...baseInput, search: '  DeEpSeEk ' });
  assert.deepEqual(deepseek.filteredProviders.map((provider) => provider.id), ['p-name']);
  assert.deepEqual(deepseek.filteredPresets.map((preset) => preset.id), ['deepseek']);
  assert.deepEqual(deepseek.filteredCustomChannels, []);
  assert.deepEqual(deepseek.counts, { all: 2, plugin: 1, template: 1, existing: 0 });

  const byId = filterAddChannelPickerItems({ ...baseInput, search: 'hidden-provider' });
  assert.deepEqual(byId.filteredProviders.map((provider) => provider.id), ['hidden-provider']);
  assert.deepEqual(byId.filteredPresets, []);
  assert.deepEqual(byId.filteredCustomChannels, []);

  const bySpec = filterAddChannelPickerItems({ ...baseInput, search: 'plugin:special-spec' });
  assert.deepEqual(bySpec.filteredProviders.map((provider) => provider.id), ['p-spec']);

  const byNpm = filterAddChannelPickerItems({ ...baseInput, search: '@AI-SDK/ANTHROPIC' });
  assert.deepEqual(byNpm.filteredProviders.map((provider) => provider.id), ['p-npm']);

  const byProtocol = filterAddChannelPickerItems({ ...baseInput, search: 'anthropic' });
  assert.deepEqual(byProtocol.filteredProviders.map((provider) => provider.id), ['p-npm']);
  assert.deepEqual(byProtocol.filteredPresets.map((preset) => preset.id), ['anthropic']);
  assert.deepEqual(
    byProtocol.filteredCustomChannels.map((channel) => channel.id),
    ['c-protocol'],
  );

  const byResponseProtocol = filterAddChannelPickerItems({
    ...baseInput,
    search: 'openai-responses',
  });
  assert.deepEqual(byResponseProtocol.filteredPresets.map((preset) => preset.id), ['openai']);

  const byBaseUrl = filterAddChannelPickerItems({ ...baseInput, search: 'relay.example.org' });
  assert.deepEqual(
    byBaseUrl.filteredCustomChannels.map((channel) => channel.id),
    ['c-url'],
  );
  assert.deepEqual(byBaseUrl.filteredProviders, []);

  const byPresetBaseUrl = filterAddChannelPickerItems({
    ...baseInput,
    search: 'api.moonshot.cn',
  });
  assert.deepEqual(byPresetBaseUrl.filteredPresets.map((preset) => preset.id), ['kimi']);

  const byCustomName = filterAddChannelPickerItems({ ...baseInput, search: 'gateway' });
  assert.deepEqual(
    byCustomName.filteredCustomChannels.map((channel) => channel.id),
    ['c-name'],
  );

  const byCustomId = filterAddChannelPickerItems({ ...baseInput, search: 'custom-xyz' });
  assert.deepEqual(
    byCustomId.filteredCustomChannels.map((channel) => channel.id),
    ['custom-xyz'],
  );

  const byTag = filterAddChannelPickerItems({ ...baseInput, search: 'promo' });
  assert.deepEqual(byTag.filteredCustomChannels.map((channel) => channel.id), ['c-tag']);

  const empty = filterAddChannelPickerItems({ ...baseInput, search: 'zzzz-no-match' });
  assert.deepEqual(empty.filteredProviders, []);
  assert.deepEqual(empty.filteredPresets, []);
  assert.deepEqual(empty.filteredCustomChannels, []);
  assert.deepEqual(empty.counts, { all: 0, plugin: 0, template: 0, existing: 0 });
});

test('providers are stably bucketed with unsigned first and locked single-account last', () => {
  const providers = [
    makeProvider('locked-single', { single: true }),
    makeProvider('multi-signed-in', { single: false }),
    makeProvider('unsigned-a', { single: false }),
    makeProvider('multi-signed-in-b', { single: false }),
    makeProvider('unsigned-single', { single: true }),
  ];
  const result = filterAddChannelPickerItems({
    providers,
    customChannels: [],
    accountCountByProvider: {
      'locked-single': 1,
      'multi-signed-in': 2,
      'unsigned-a': 0,
      'multi-signed-in-b': 3,
      'unsigned-single': 0,
    },
  });
  assert.deepEqual(
    result.filteredProviders.map((provider) => provider.id),
    [
      'unsigned-a',
      'unsigned-single',
      'multi-signed-in',
      'multi-signed-in-b',
      'locked-single',
    ],
  );
});

test('counts follow the search term for every category', () => {
  const providers = [
    makeProvider('kimi-provider', { name: 'Kimi Plugin' }),
    makeProvider('other-provider', { name: 'Other' }),
  ];
  const customChannels = [
    makeCustomChannel('kimi-custom', { name: 'Kimi Custom' }),
    makeCustomChannel('other-custom', { name: 'Other Custom' }),
  ];
  for (const category of ['all', 'plugin', 'template', 'existing'] as const) {
    const result = filterAddChannelPickerItems({
      providers,
      customChannels,
      accountCountByProvider: {},
      search: 'kimi',
      category,
    });
    assert.deepEqual(result.counts, { plugin: 1, template: 1, existing: 1, all: 3 });
    assert.deepEqual(result.filteredProviders.map((provider) => provider.id), ['kimi-provider']);
    assert.deepEqual(result.filteredPresets.map((preset) => preset.id), ['kimi']);
    assert.deepEqual(
      result.filteredCustomChannels.map((channel) => channel.id),
      ['kimi-custom'],
    );
  }
});

test('a custom preset list also drops its blank entry', () => {
  const presets = [
    { id: 'blank', label: '', protocol: 'openai-chat' as const, baseUrl: '' },
    {
      id: 'acme',
      label: 'Acme AI',
      protocol: 'openai-chat' as const,
      baseUrl: 'https://acme.test/v1',
    },
  ];
  const result = filterAddChannelPickerItems({
    providers: [],
    presets,
    customChannels: [],
    accountCountByProvider: {},
    search: 'acme',
  });
  assert.deepEqual(result.filteredPresets.map((preset) => preset.id), ['acme']);
  assert.equal(result.counts.template, 1);
});
