/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { updatePresetModels, type PresetModel } from '../../../../../constants/presetModels.ts';
import { extractOmpProviderFromCcSwitch } from '../../../../../features/coding/oh_my_pi/utils/importMapping.ts';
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
        max: { reasoningEffort: 'max' as const },
      },
    },
    {
      id: 'claude-opus-4-8',
      name: 'Claude Opus 4.8',
      contextLimit: 1000000,
      outputLimit: 128000,
      reasoning: true,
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

test('extractOmpProviderFromCcSwitch builds enriched models with anthropic thinking for every deduped env model id', () => {
  const imported = extractOmpProviderFromCcSwitch(
    candidate({
      ANTHROPIC_BASE_URL: 'https://relay.test',
      ANTHROPIC_AUTH_TOKEN: 'sk-test',
      ANTHROPIC_MODEL: 'claude-sonnet-4-6',
      ANTHROPIC_DEFAULT_SONNET_MODEL: ' claude-sonnet-4-6 ',
      ANTHROPIC_DEFAULT_OPUS_MODEL: 'claude-opus-4-8',
      ANTHROPIC_DEFAULT_HAIKU_MODEL: '',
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
    thinking: {
      mode: 'anthropic-adaptive',
      efforts: ['low', 'high', 'max'],
      defaultLevel: 'high',
    },
  });
  assert.equal(models[1].contextWindow, 1000000);
  assert.deepEqual(models[2], { id: 'unknown-model' });
});

test('extractOmpProviderFromCcSwitch strips [1m] markers only for preset lookup and preserves id casing', () => {
  const imported = extractOmpProviderFromCcSwitch(
    candidate({
      ANTHROPIC_BASE_URL: 'https://relay.test',
      ANTHROPIC_MODEL: 'CLAUDE-OPUS-4-8[1m]',
    }),
  );

  const models = imported?.modelsProvider.models as Record<string, unknown>[];
  assert.equal(models[0].id, 'CLAUDE-OPUS-4-8[1m]');
  assert.equal(models[0].name, 'Claude Opus 4.8');
  assert.equal(models[0].contextWindow, 1000000);
});

test('extractOmpProviderFromCcSwitch returns empty models without model env vars and null without credentials', () => {
  const imported = extractOmpProviderFromCcSwitch(
    candidate({ ANTHROPIC_BASE_URL: 'https://relay.test' }),
  );
  assert.deepEqual(imported?.modelsProvider.models, []);

  assert.equal(extractOmpProviderFromCcSwitch(candidate({ ANTHROPIC_MODEL: 'claude-sonnet-4-6' })), null);
  assert.equal(
    extractOmpProviderFromCcSwitch(candidate({}, { settingsConfig: '{ invalid' })),
    null,
  );
});
