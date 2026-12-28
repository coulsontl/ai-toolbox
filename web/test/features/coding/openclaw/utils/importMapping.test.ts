/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { updatePresetModels, type PresetModel } from '../../../../../constants/presetModels.ts';
import { extractOpenClawProviderFromCcSwitch } from '../../../../../features/coding/openclaw/utils/importMapping.ts';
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
    },
    {
      id: 'claude-opus-4-8',
      name: 'Claude Opus 4.8',
      contextLimit: 1000000,
      outputLimit: 128000,
      reasoning: true,
      modalities: { input: ['text', 'image'], output: ['text'] },
    },
  ],
  '@ai-sdk/openai-compatible': [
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
  settingsConfig: CcSwitchProviderCandidate['settingsConfig'],
  overrides: Partial<CcSwitchProviderCandidate> = {},
): CcSwitchProviderCandidate => ({
  providerId: 'ccs:claude:relay',
  rawId: 'relay',
  name: 'Relay',
  appType: 'claude',
  normalizedCategory: 'custom',
  settingsConfig,
  hasApiKey: true,
  isLocalEndpoint: false,
  ...overrides,
});

test('claude rows build enriched OpenClaw models from every env model id', () => {
  const provider = extractOpenClawProviderFromCcSwitch(
    candidate({
      env: {
        ANTHROPIC_BASE_URL: 'https://relay.test',
        ANTHROPIC_AUTH_TOKEN: 'sk-test',
        ANTHROPIC_MODEL: 'claude-sonnet-4-6',
        ANTHROPIC_DEFAULT_SONNET_MODEL: ' claude-sonnet-4-6 ',
        ANTHROPIC_DEFAULT_OPUS_MODEL: 'claude-opus-4-8[1m]',
        ANTHROPIC_DEFAULT_HAIKU_MODEL: '   ',
        CLAUDE_CODE_SUBAGENT_MODEL: 'unknown-model',
        ANTHROPIC_CUSTOM_MODEL_OPTION: 'claude-opus-4-8[1m]',
      },
    }),
  );

  assert.equal(provider?.api, 'anthropic-messages');
  assert.equal(provider?.baseUrl, 'https://relay.test');
  assert.equal(provider?.apiKey, 'sk-test');
  assert.deepEqual(provider?.models, [
    {
      id: 'claude-sonnet-4-6',
      name: 'Claude Sonnet 4.6',
      contextWindow: 200000,
      maxTokens: 64000,
      reasoning: true,
      input: ['text', 'image'],
    },
    {
      id: 'claude-opus-4-8[1m]',
      name: 'Claude Opus 4.8',
      contextWindow: 1000000,
      maxTokens: 128000,
      reasoning: true,
      input: ['text', 'image'],
    },
    {
      id: 'unknown-model',
      name: 'unknown-model',
      reasoning: true,
      input: ['text', 'image'],
    },
  ]);
});

test('native openclaw rows keep explicit fields and fill missing model metadata from presets', () => {
  const provider = extractOpenClawProviderFromCcSwitch(
    candidate(
      JSON.stringify({
        baseUrl: 'https://relay.test/v1',
        apiKey: 'sk-native',
        api: 'openai-completions',
        headers: { 'X-Test': '1' },
        models: [
          {
            id: 'minimax-m3',
            name: 'Custom MiniMax',
            contextWindow: 123,
            reasoning: false,
            alias: 'mm',
          },
          { id: 'claude-sonnet-4-6' },
          { id: '' },
          'not-an-object',
        ],
      }),
      { appType: 'openclaw', providerId: 'relay', rawId: 'relay' },
    ),
  );

  assert.equal(provider?.baseUrl, 'https://relay.test/v1');
  assert.equal(provider?.apiKey, 'sk-native');
  assert.equal(provider?.api, 'openai-completions');
  assert.deepEqual(provider?.headers, { 'X-Test': '1' });
  assert.deepEqual(provider?.models, [
    {
      id: 'minimax-m3',
      name: 'Custom MiniMax',
      contextWindow: 123,
      reasoning: false,
      alias: 'mm',
      maxTokens: 131072,
      input: ['text', 'image'],
    },
    {
      id: 'claude-sonnet-4-6',
      name: 'Claude Sonnet 4.6',
      contextWindow: 200000,
      maxTokens: 64000,
      reasoning: true,
      input: ['text', 'image'],
    },
  ]);
});

test('native openclaw rows normalize partial model costs', () => {
  const provider = extractOpenClawProviderFromCcSwitch(
    candidate(
      {
        api: 'openai-completions',
        models: [
          {
            id: 'partial-cost',
            cost: { input: 1, output: 2, cache_read: 0.5 },
          },
          { id: 'empty-cost', cost: {} },
          { id: 'null-cost', cost: null },
        ],
      },
      { appType: 'openclaw', providerId: 'relay', rawId: 'relay' },
    ),
  );

  const models = provider?.models ?? [];
  assert.deepEqual(models[0].cost, {
    input: 1,
    output: 2,
    cacheRead: 0.5,
    cacheWrite: 0,
  });
  assert.equal('cost' in models[1], false);
  assert.equal('cost' in models[2], false);
});

test('native openclaw rows fill a missing name from the preset and reject broken settings', () => {
  const provider = extractOpenClawProviderFromCcSwitch(
    candidate(
      {
        api: 'anthropic-messages',
        models: [{ id: 'CLAUDE-SONNET-4-6' }],
      },
      { appType: 'openclaw' },
    ),
  );

  assert.deepEqual(provider, {
    api: 'anthropic-messages',
    models: [
      {
        id: 'CLAUDE-SONNET-4-6',
        name: 'Claude Sonnet 4.6',
        contextWindow: 200000,
        maxTokens: 64000,
        reasoning: true,
        input: ['text', 'image'],
      },
    ],
  });

  assert.equal(
    extractOpenClawProviderFromCcSwitch(
      candidate('not json', { appType: 'openclaw' }),
    ),
    null,
  );
  assert.equal(
    extractOpenClawProviderFromCcSwitch(
      candidate({}, { appType: 'openclaw' }),
    ),
    null,
  );
});
