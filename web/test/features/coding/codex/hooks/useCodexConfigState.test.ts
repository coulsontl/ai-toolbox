/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { normalizeCodexCatalogModels } from '../../../../../features/coding/codex/utils/codexCatalogModels.ts';
import {
  buildCodexSettingsConfig,
  normalizeCodexModelDiscoveryEnabled,
  normalizeCodexRequiresOpenaiAuthMode,
  parseCodexSettingsConfig,
  readCodexModelDiscoveryEnabled,
} from '../../../../../features/coding/codex/utils/codexSettingsConfig.ts';
import { extractCodexModel } from '../../../../../utils/codexConfigUtils.ts';

test('parseCodexSettingsConfig accepts JSON objects and rejects other top-level values', () => {
  assert.deepEqual(parseCodexSettingsConfig('{"config":"model = \\"gpt-5.6\\""}'), {
    config: 'model = "gpt-5.6"',
  });
  assert.deepEqual(parseCodexSettingsConfig('null'), {});
  assert.deepEqual(parseCodexSettingsConfig('[]'), {});
  assert.deepEqual(parseCodexSettingsConfig('{invalid'), {});
});

test('normalizeCodexCatalogModels preserves image capability metadata', () => {
  const models = normalizeCodexCatalogModels([
    {
      model: ' text-only-model ',
      displayName: ' Text Only ',
      contextWindow: '128,000',
      supportsImage: false,
      vision: false,
      attachment: false,
      modalities: {
        input: [' text ', 'image', ''],
        output: [' text '],
      },
    },
    {
      model: 'vision-model',
      supportsImage: true,
      modalities: {
        input: ['text', 'image'],
      },
    },
  ]);

  assert.deepEqual(models, [
    {
      model: 'text-only-model',
      displayName: 'Text Only',
      contextWindow: 128000,
      supportsImage: false,
      vision: false,
      attachment: false,
      modalities: {
        input: ['text', 'image'],
        output: ['text'],
      },
    },
    {
      model: 'vision-model',
      supportsImage: true,
      modalities: {
        input: ['text', 'image'],
      },
    },
  ]);
});

test('normalizeCodexCatalogModels keeps same model with distinct display names but collapses identical rows', () => {
  const models = normalizeCodexCatalogModels([
    { model: 'terra', displayName: 'luna' },
    { model: 'terra', displayName: 'luna' }, // fully identical → collapsed
    { model: 'terra', displayName: 'terra' }, // same model, distinct name → kept
    { model: 'terra' }, // same model, no display name → kept as its own row
  ]);

  assert.deepEqual(
    models.map((item) => ({ model: item.model, displayName: item.displayName })),
    [
      { model: 'terra', displayName: 'luna' },
      { model: 'terra', displayName: 'terra' },
      { model: 'terra', displayName: undefined },
    ],
  );
});

test('normalizeCodexCatalogModels preserves reasoning levels and drops empty values', () => {
  const models = normalizeCodexCatalogModels([
    {
      model: 'glm-5.2',
      displayName: 'GLM 5.2',
      reasoningLevels: ['high', 'low', 'bogus', '  '],
      defaultReasoningLevel: '  high  ',
    },
    {
      model: 'deepseek-v4',
      displayName: 'DeepSeek V4',
      reasoningLevels: [],
      defaultReasoningLevel: '',
    },
  ]);

  // Empty/whitespace entries are dropped; non-canonical tokens like "bogus"
  // survive here (canonical filtering happens later at catalog-generation).
  assert.deepEqual(models, [
    {
      model: 'glm-5.2',
      displayName: 'GLM 5.2',
      reasoningLevels: ['high', 'low', 'bogus'],
      defaultReasoningLevel: 'high',
    },
    {
      model: 'deepseek-v4',
      displayName: 'DeepSeek V4',
    },
  ]);
});

test('normalizeCodexCatalogModels preserves service tiers and drops empty values', () => {
  const models = normalizeCodexCatalogModels([
    {
      model: 'glm-5.2',
      displayName: 'GLM 5.2',
      serviceTiers: ['priority', 'ultrafast', 'bogus', '  '],
    },
    {
      model: 'deepseek-v4',
      displayName: 'DeepSeek V4',
      serviceTiers: [],
    },
  ]);

  // Empty/whitespace entries are dropped; non-canonical tokens like "bogus"
  // survive here (canonical filtering happens later at catalog-generation).
  assert.deepEqual(models, [
    {
      model: 'glm-5.2',
      displayName: 'GLM 5.2',
      serviceTiers: ['priority', 'ultrafast', 'bogus'],
    },
    {
      model: 'deepseek-v4',
      displayName: 'DeepSeek V4',
    },
  ]);
});

test('buildCodexSettingsConfig persists provider-level auto review model override', () => {
  const settingsConfig = JSON.parse(buildCodexSettingsConfig({
    category: 'custom',
    apiKey: 'sk-test',
    baseUrl: 'https://api.example.com/v1',
    model: 'gpt-5.5',
    config: 'model_provider = "custom"',
    catalogModels: [
      {
        model: 'gpt-5.5',
        displayName: 'GPT 5.5',
      },
    ],
    autoReviewModelOverride: ' gpt-5.5 ',
    auth: {},
  }));

  assert.equal(settingsConfig.autoReviewModelOverride, 'gpt-5.5');
  assert.deepEqual(settingsConfig.modelCatalog.models, [
    {
      model: 'gpt-5.5',
      displayName: 'GPT 5.5',
    },
  ]);
});

test('buildCodexSettingsConfig omits empty auto review model override', () => {
  const settingsConfig = JSON.parse(buildCodexSettingsConfig({
    category: 'custom',
    apiKey: 'sk-test',
    baseUrl: 'https://api.example.com/v1',
    model: 'gpt-5.5',
    config: 'model_provider = "custom"',
    catalogModels: [{ model: 'gpt-5.5' }],
    autoReviewModelOverride: '   ',
    auth: {},
  }));

  assert.equal(settingsConfig.autoReviewModelOverride, undefined);
});

test('buildCodexSettingsConfig persists the explicit requires_openai_auth override', () => {
  // issue #394: the override must survive a full settingsConfig rebuild, which is
  // what every catalog-only edit does (persistProviderCatalog).
  const settingsConfig = JSON.parse(buildCodexSettingsConfig({
    category: 'custom',
    apiKey: '',
    baseUrl: 'https://api.example.com/api/codex/backend-api/codex',
    model: 'gpt-5.6-terra',
    config: 'model_provider = "custom"',
    catalogModels: [],
    requiresOpenaiAuthMode: 'keep',
    auth: {},
  }));

  assert.equal(settingsConfig.requiresOpenaiAuthMode, 'keep');
});

test('buildCodexSettingsConfig omits the auto requires_openai_auth selection', () => {
  // `auto` is the absent key: writing it back would turn "no opinion" into a
  // stored value and pin the provider against future changes to the rule.
  const settingsConfig = JSON.parse(buildCodexSettingsConfig({
    category: 'custom',
    apiKey: 'sk-test',
    baseUrl: 'https://api.example.com/v1',
    model: 'gpt-5.5',
    config: 'model_provider = "custom"',
    catalogModels: [],
    requiresOpenaiAuthMode: 'auto',
    auth: {},
  }));

  assert.equal(settingsConfig.requiresOpenaiAuthMode, undefined);
});

test('buildCodexSettingsConfig omits the override for official providers', () => {
  const settingsConfig = JSON.parse(buildCodexSettingsConfig({
    category: 'official',
    apiKey: '',
    baseUrl: '',
    model: 'gpt-5.5',
    config: 'model_provider = "custom"',
    catalogModels: [],
    requiresOpenaiAuthMode: 'keep',
    auth: {},
  }));

  assert.equal(settingsConfig.requiresOpenaiAuthMode, undefined);
});

test('normalizeCodexRequiresOpenaiAuthMode drops auto and unknown values', () => {
  assert.equal(normalizeCodexRequiresOpenaiAuthMode('keep'), 'keep');
  assert.equal(normalizeCodexRequiresOpenaiAuthMode('strip'), 'strip');
  assert.equal(normalizeCodexRequiresOpenaiAuthMode('auto'), undefined);
  assert.equal(normalizeCodexRequiresOpenaiAuthMode('KEEP'), undefined);
  assert.equal(normalizeCodexRequiresOpenaiAuthMode(''), undefined);
  assert.equal(normalizeCodexRequiresOpenaiAuthMode(undefined), undefined);
  assert.equal(normalizeCodexRequiresOpenaiAuthMode(true), undefined);
});

test('buildCodexSettingsConfig keeps the default model independent from model mappings', () => {
  const settingsConfig = JSON.parse(buildCodexSettingsConfig({
    category: 'custom',
    apiKey: 'sk-test',
    baseUrl: 'https://api.example.com/v1',
    model: 'gpt-5.4',
    config: 'model_provider = "custom"',
    catalogModels: [
      { model: 'glm-5.2', displayName: 'GLM 5.2' },
      { model: 'deepseek-v4', displayName: 'DeepSeek V4' },
    ],
    auth: {},
  }));

  assert.equal(extractCodexModel(settingsConfig.config), 'gpt-5.4');
  assert.deepEqual(settingsConfig.modelCatalog.models.map((item: { model: string }) => item.model), [
    'glm-5.2',
    'deepseek-v4',
  ]);
});

test('buildCodexSettingsConfig does not promote a model mapping when the default model is empty', () => {
  const settingsConfig = JSON.parse(buildCodexSettingsConfig({
    category: 'custom',
    apiKey: 'sk-test',
    baseUrl: 'https://api.example.com/v1',
    model: '',
    config: 'model = "old-model"\nmodel_provider = "custom"',
    catalogModels: [{ model: 'glm-5.2', displayName: 'GLM 5.2' }],
    auth: {},
  }));

  assert.equal(extractCodexModel(settingsConfig.config), undefined);
  assert.equal(settingsConfig.modelCatalog.models[0].model, 'glm-5.2');
});

test('normalizeCodexModelDiscoveryEnabled only enables an explicit boolean true', () => {
  assert.equal(normalizeCodexModelDiscoveryEnabled(true), true);
  assert.equal(normalizeCodexModelDiscoveryEnabled(false), false);
  assert.equal(normalizeCodexModelDiscoveryEnabled('true'), false);
  assert.equal(normalizeCodexModelDiscoveryEnabled(1), false);
  assert.equal(normalizeCodexModelDiscoveryEnabled(null), false);
  assert.equal(normalizeCodexModelDiscoveryEnabled(undefined), false);
});

test('buildCodexSettingsConfig persists model discovery only when enabled on a custom provider', () => {
  const baseInput = {
    category: 'custom' as const,
    apiKey: 'sk-test',
    baseUrl: 'https://api.example.com/v1',
    model: 'gpt-5.5',
    config: 'model_provider = "custom"',
    catalogModels: [{ model: 'gpt-5.5', displayName: 'GPT 5.5' }],
    auth: {},
  };

  const enabled = JSON.parse(buildCodexSettingsConfig({
    ...baseInput,
    modelDiscoveryEnabled: true,
  }));
  assert.equal(enabled.modelDiscoveryEnabled, true);
  assert.deepEqual(enabled.modelCatalog.models, [
    { model: 'gpt-5.5', displayName: 'GPT 5.5' },
  ]);

  const disabled = JSON.parse(buildCodexSettingsConfig({
    ...baseInput,
    modelDiscoveryEnabled: false,
  }));
  assert.equal('modelDiscoveryEnabled' in disabled, false);

  const omitted = JSON.parse(buildCodexSettingsConfig(baseInput));
  assert.equal('modelDiscoveryEnabled' in omitted, false);
});

test('buildCodexSettingsConfig ignores model discovery for official providers', () => {
  const official = JSON.parse(buildCodexSettingsConfig({
    category: 'official',
    apiKey: '',
    baseUrl: '',
    model: 'gpt-5.5',
    config: 'model_provider = "custom"',
    catalogModels: [],
    modelDiscoveryEnabled: true,
    auth: {},
  }));

  assert.equal('modelDiscoveryEnabled' in official, false);
});

test('readCodexModelDiscoveryEnabled reads camelCase and snake_case records', () => {
  const readRaw = (raw: Record<string, unknown>) =>
    readCodexModelDiscoveryEnabled(
      raw as unknown as Parameters<typeof readCodexModelDiscoveryEnabled>[0],
    );

  assert.equal(readCodexModelDiscoveryEnabled(undefined), false);
  assert.equal(readCodexModelDiscoveryEnabled({}), false);
  assert.equal(readRaw({ modelDiscoveryEnabled: true }), true);
  assert.equal(readRaw({ modelDiscoveryEnabled: false }), false);
  // camelCase wins when both spellings exist, matching the backend reader.
  assert.equal(
    readRaw({ modelDiscoveryEnabled: false, model_discovery_enabled: true }),
    false,
  );
  assert.equal(readRaw({ model_discovery_enabled: true }), true);
  assert.equal(readRaw({ model_discovery_enabled: false }), false);
  assert.equal(readRaw({ modelDiscoveryEnabled: 'true' }), false);
  assert.equal(readRaw({ model_discovery_enabled: 'true' }), false);
});

test('model discovery echoes from stored settingsConfig and survives a full rebuild', () => {
  // Legacy/foreign spelling still turns the switch on when the form reopens.
  const stored = parseCodexSettingsConfig(JSON.stringify({
    auth: { OPENAI_API_KEY: 'sk-test' },
    config: 'model_provider = "custom"\nbase_url = "https://api.example.com/v1"',
    modelCatalog: { models: [{ model: 'gpt-5.5', displayName: 'GPT 5.5' }] },
    model_discovery_enabled: true,
  }));
  const echoed = readCodexModelDiscoveryEnabled(stored);
  assert.equal(echoed, true);

  // Catalog-only edits rebuild settingsConfig via buildCodexSettingsConfig; the
  // opt-in and catalog must both survive and be written in camelCase.
  const rebuilt = JSON.parse(buildCodexSettingsConfig({
    category: 'custom',
    apiKey: stored.auth?.OPENAI_API_KEY || '',
    baseUrl: 'https://api.example.com/v1',
    model: 'gpt-5.5',
    config: stored.config || '',
    catalogModels: stored.modelCatalog?.models || [],
    modelDiscoveryEnabled: echoed,
    auth: stored.auth || {},
  }));
  assert.equal(rebuilt.modelDiscoveryEnabled, true);
  assert.deepEqual(rebuilt.modelCatalog.models, [
    { model: 'gpt-5.5', displayName: 'GPT 5.5' },
  ]);

  // Turning the switch off removes the key entirely (absent means off).
  const turnedOff = JSON.parse(buildCodexSettingsConfig({
    category: 'custom',
    apiKey: stored.auth?.OPENAI_API_KEY || '',
    baseUrl: 'https://api.example.com/v1',
    model: 'gpt-5.5',
    config: stored.config || '',
    catalogModels: stored.modelCatalog?.models || [],
    modelDiscoveryEnabled: false,
    auth: stored.auth || {},
  }));
  assert.equal('modelDiscoveryEnabled' in turnedOff, false);
});
