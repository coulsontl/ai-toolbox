/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  updateModelsDevCatalog,
  updatePresetModels,
  type PresetModel,
} from '../../../../../constants/presetModels.ts';
import { extractPiProviderFromCcSwitch } from '../../../../../features/coding/pi/utils/importMapping.ts';
import type { CcSwitchProviderCandidate } from '../../../../../services/ccSwitchApi.ts';

const presetFixtures: Record<string, PresetModel[]> = {
  '@ai-sdk/anthropic': [
    {
      id: 'claude-sonnet-4-6',
      name: 'Claude Sonnet 4.6',
      contextLimit: 200000,
      outputLimit: 64000,
      reasoning: true,
      modalities: { input: ['text', 'image'], output: ['text'] },
      cost: { input: 3, output: 15, cacheRead: 0.3, cacheWrite: 3.75 },
      variants: {
        low: { reasoningEffort: 'low' as const },
        high: { reasoningEffort: 'high' as const },
      },
    },
    {
      id: 'claude-opus-4-8',
      name: 'Claude Opus 4.8',
      contextLimit: 1000000,
      outputLimit: 128000,
      reasoning: true,
      modalities: { input: ['text', 'image', 'pdf'], output: ['text'] },
      variants: {
        low: { reasoningEffort: 'low' as const },
      },
    },
    {
      id: 'MiniMax-M3',
      name: 'MiniMax M3',
      contextLimit: 204800,
      outputLimit: 131072,
      reasoning: true,
      modalities: { input: ['text', 'image'], output: ['text'] },
    },
  ],
};

updatePresetModels(presetFixtures);

const candidate = (
  env: Record<string, unknown>,
  overrides: Partial<CcSwitchProviderCandidate> = {},
): CcSwitchProviderCandidate => ({
  providerId: 'ccs:claude:relay',
  rawId: 'relay',
  name: 'Relay',
  appType: 'claude',
  normalizedCategory: 'custom',
  settingsConfig: { env },
  hasApiKey: true,
  isLocalEndpoint: false,
  ...overrides,
});

test('extractPiProviderFromCcSwitch builds enriched models for every deduped env model id', () => {
  const imported = extractPiProviderFromCcSwitch(
    candidate({
      ANTHROPIC_BASE_URL: 'https://relay.test',
      ANTHROPIC_AUTH_TOKEN: 'sk-test',
      ANTHROPIC_MODEL: 'claude-sonnet-4-6',
      ANTHROPIC_DEFAULT_SONNET_MODEL: ' claude-sonnet-4-6 ',
      ANTHROPIC_DEFAULT_OPUS_MODEL: 'claude-opus-4-8',
      ANTHROPIC_DEFAULT_HAIKU_MODEL: '   ',
      CLAUDE_CODE_SUBAGENT_MODEL: 'unknown-model',
      ANTHROPIC_CUSTOM_MODEL_OPTION: 'claude-sonnet-4-6',
    }),
  );

  assert.equal(imported?.providerKey, 'ccs:claude:relay');
  assert.equal(imported?.displayName, 'Relay');
  assert.equal(imported?.modelsProvider.api, 'anthropic-messages');
  assert.equal(imported?.modelsProvider.baseUrl, 'https://relay.test');
  assert.equal(imported?.modelsProvider.apiKey, 'sk-test');

  const models = imported?.modelsProvider.models as Record<string, unknown>[];
  assert.deepEqual(models.map((model) => model.id), [
    'claude-sonnet-4-6',
    'claude-opus-4-8',
    'unknown-model',
  ]);
  assert.deepEqual(models[0], {
    id: 'claude-sonnet-4-6',
    name: 'Claude Sonnet 4.6',
    reasoning: true,
    input: ['text', 'image'],
    contextWindow: 200000,
    maxTokens: 64000,
    cost: { input: 3, output: 15, cacheRead: 0.3, cacheWrite: 3.75 },
    thinkingLevelMap: { low: 'low', high: 'high' },
  });
  assert.equal(models[1].id, 'claude-opus-4-8');
  assert.equal(models[1].contextWindow, 1000000);
  assert.deepEqual(models[2], { id: 'unknown-model' });
});

test('extractPiProviderFromCcSwitch keeps model id casing while matching presets case-insensitively', () => {
  const imported = extractPiProviderFromCcSwitch(
    candidate({
      ANTHROPIC_BASE_URL: 'https://relay.test',
      ANTHROPIC_MODEL: 'minimax-m3',
    }),
  );

  const models = imported?.modelsProvider.models as Record<string, unknown>[];
  assert.equal(models[0].id, 'minimax-m3');
  assert.equal(models[0].name, 'MiniMax M3');
  assert.equal(models[0].contextWindow, 204800);
});

test('extractPiProviderFromCcSwitch matches presets after stripping [1m] markers but keeps the original id', () => {
  const imported = extractPiProviderFromCcSwitch(
    candidate({
      ANTHROPIC_BASE_URL: 'https://relay.test',
      ANTHROPIC_MODEL: 'claude-opus-4-8[1m]',
      ANTHROPIC_DEFAULT_HAIKU_MODEL: 'claude-sonnet-4-6 [200k]',
    }),
  );

  const models = imported?.modelsProvider.models as Record<string, unknown>[];
  assert.equal(models[0].id, 'claude-opus-4-8[1m]');
  assert.equal(models[0].name, 'Claude Opus 4.8');
  assert.equal(models[0].contextWindow, 1000000);
  assert.equal(models[1].id, 'claude-sonnet-4-6 [200k]');
  assert.equal(models[1].name, 'Claude Sonnet 4.6');
});

test('extractPiProviderFromCcSwitch applies L2 models.dev catalog entries through findPresetModelById', () => {
  updateModelsDevCatalog({
    status: {
      source: 'cache',
      updatedAt: '2026-12-16T00:00:00Z',
      providerCount: 1,
      modelCount: 1,
    },
    models: [
      {
        id: 'catalog-only-model',
        name: 'Catalog Only Model',
        npm: '@ai-sdk/openai-compatible',
        providerId: 'openrouter',
        contextLimit: 128000,
        outputLimit: 8192,
        reasoning: true,
        modalities: { input: ['text'], output: ['text'] },
      },
    ],
  });

  const imported = extractPiProviderFromCcSwitch(
    candidate({
      ANTHROPIC_BASE_URL: 'https://relay.test',
      ANTHROPIC_MODEL: 'catalog-only-model',
    }),
  );

  const models = imported?.modelsProvider.models as Record<string, unknown>[];
  assert.equal(models[0].id, 'catalog-only-model');
  assert.equal(models[0].name, 'Catalog Only Model');
  assert.equal(models[0].contextWindow, 128000);
  assert.equal(models[0].maxTokens, 8192);
  assert.equal(models[0].reasoning, true);
});

test('extractPiProviderFromCcSwitch fills a missing L2 cacheWrite rate with 0', () => {
  updateModelsDevCatalog({
    status: {
      source: 'cache',
      updatedAt: '2026-12-16T00:00:00Z',
      providerCount: 1,
      modelCount: 1,
    },
    models: [
      {
        id: 'catalog-missing-cache-write',
        name: 'Catalog Missing Cache Write',
        npm: '@ai-sdk/openai-compatible',
        providerId: 'openrouter',
        cost: { input: 1, output: 2, cache_read: 0.1 },
      },
    ],
  });

  const imported = extractPiProviderFromCcSwitch(
    candidate({
      ANTHROPIC_BASE_URL: 'https://relay.test',
      ANTHROPIC_MODEL: 'catalog-missing-cache-write',
    }),
  );

  const models = imported?.modelsProvider.models as Record<string, unknown>[];
  assert.deepEqual(models[0].cost, {
    input: 1,
    output: 2,
    cacheRead: 0.1,
    cacheWrite: 0,
  });
});

test('extractPiProviderFromCcSwitch returns empty models without model env vars and null without credentials', () => {
  const imported = extractPiProviderFromCcSwitch(
    candidate({
      ANTHROPIC_BASE_URL: 'https://relay.test',
      ANTHROPIC_AUTH_TOKEN: 'sk-test',
    }),
  );
  assert.deepEqual(imported?.modelsProvider.models, []);

  assert.equal(
    extractPiProviderFromCcSwitch(candidate({ ANTHROPIC_MODEL: 'claude-sonnet-4-6' })),
    null,
  );
  assert.equal(
    extractPiProviderFromCcSwitch(candidate({}, { settingsConfig: 'not json' })),
    null,
  );
});
