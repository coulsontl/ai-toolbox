/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import { updatePresetModels, type PresetModel } from '../../../../../constants/presetModels.ts';
import { extractOpenCodeProviderFromCcSwitch } from '../../../../../features/coding/opencode/utils/importMapping.ts';
import type { CcSwitchProviderCandidate } from '../../../../../services/ccSwitchApi.ts';

const presetFixtures: Record<string, PresetModel[]> = {
  '@ai-sdk/anthropic': [
    {
      id: 'claude-sonnet-4-6',
      name: 'Claude Sonnet 4.6',
      contextLimit: 200000,
      outputLimit: 64000,
      modalities: { input: ['text', 'image'], output: ['text'] },
      reasoning: true,
      attachment: true,
      tool_call: true,
      temperature: false,
      options: { 'preset-option': true },
      variants: {
        low: { reasoningEffort: 'low' },
        high: { reasoningEffort: 'high' },
      },
    },
    {
      id: 'claude-opus-4-8',
      name: 'Claude Opus 4.8',
      contextLimit: 1000000,
      outputLimit: 128000,
      reasoning: true,
    },
    {
      id: 'context-only-model',
      name: 'Context Only',
      contextLimit: 100000,
    },
  ],
  '@ai-sdk/google': [
    {
      id: 'gemini-thinking',
      name: 'Gemini Thinking',
      contextLimit: 1000000,
      outputLimit: 65536,
      modalities: { input: ['text', 'image'], output: ['text'] },
      reasoning: true,
      variants: {
        high: { thinkingConfig: { thinkingLevel: 'high' } },
      },
    },
  ],
};

updatePresetModels(presetFixtures);

const candidate = (
  settingsConfig: CcSwitchProviderCandidate['settingsConfig'],
  overrides: Partial<CcSwitchProviderCandidate> = {},
): CcSwitchProviderCandidate => ({
  providerId: 'relay',
  rawId: 'relay',
  name: 'Relay',
  appType: 'opencode',
  normalizedCategory: 'custom',
  settingsConfig,
  hasApiKey: true,
  isLocalEndpoint: false,
  ...overrides,
});

test('parses CC Switch OpenCode provider settings and enriches missing model fields from presets', () => {
  const provider = extractOpenCodeProviderFromCcSwitch(
    candidate(
      JSON.stringify({
        npm: '@ai-sdk/anthropic',
        name: 'Relay',
        options: { baseURL: 'https://relay.test', apiKey: 'sk-1' },
        whitelist: ['claude-sonnet-4-6'],
        blacklist: ['custom'],
        models: {
          'claude-sonnet-4-6': {},
          custom: { name: 'Custom' },
        },
      }),
    ),
  );

  assert.equal(provider?.npm, '@ai-sdk/anthropic');
  assert.equal(provider?.name, 'Relay');
  assert.deepEqual(provider?.options, {
    baseURL: 'https://relay.test',
    apiKey: 'sk-1',
  });
  assert.deepEqual(provider?.whitelist, ['claude-sonnet-4-6']);
  assert.deepEqual(provider?.blacklist, ['custom']);
  assert.deepEqual(provider?.models['claude-sonnet-4-6'], {
    name: 'Claude Sonnet 4.6',
    limit: { context: 200000, output: 64000 },
    modalities: { input: ['text', 'image'], output: ['text'] },
    reasoning: true,
    attachment: true,
    tool_call: true,
    temperature: false,
    options: { 'preset-option': true },
    variants: {
      low: { reasoningEffort: 'low' },
      high: { reasoningEffort: 'high' },
    },
  });
  assert.deepEqual(provider?.models.custom, { name: 'Custom' });
});

test('replaces a model name that only echoes the model id with the preset name', () => {
  const provider = extractOpenCodeProviderFromCcSwitch(
    candidate({
      npm: '@ai-sdk/anthropic',
      models: {
        'claude-opus-4-8': { name: 'claude-opus-4-8' },
        'claude-sonnet-4-6': { name: 'Keep My Name' },
      },
    }),
  );

  assert.equal(provider?.models['claude-opus-4-8'].name, 'Claude Opus 4.8');
  assert.equal(provider?.models['claude-sonnet-4-6'].name, 'Keep My Name');
});

test('explicit model fields are preserved and missing limit sides are filled from the preset', () => {
  const provider = extractOpenCodeProviderFromCcSwitch(
    candidate({
      npm: '@ai-sdk/anthropic',
      models: {
        'claude-sonnet-4-6': {
          id: 'keep-id',
          name: 'My Name',
          limit: { context: 1234 },
          modalities: { input: ['text'] },
          reasoning: false,
          attachment: false,
          tool_call: false,
          temperature: true,
          options: { custom: 1 },
          variants: { custom: { reasoningEffort: 'medium' as const } },
        },
        'claude-opus-4-8': {
          limit: { context: 111, output: 222 },
        },
      },
    }),
  );

  assert.deepEqual(provider?.models['claude-sonnet-4-6'], {
    id: 'keep-id',
    name: 'My Name',
    limit: { context: 1234, output: 64000 },
    modalities: { input: ['text'] },
    reasoning: false,
    attachment: false,
    tool_call: false,
    temperature: true,
    options: { custom: 1 },
    variants: { custom: { reasoningEffort: 'medium' } },
  });
  assert.deepEqual(provider?.models['claude-opus-4-8'].limit, {
    context: 111,
    output: 222,
  });
});

test('never writes a one-sided limit when the preset only declares one side', () => {
  const provider = extractOpenCodeProviderFromCcSwitch(
    candidate({
      npm: '@ai-sdk/anthropic',
      models: {
        'context-only-model': {},
      },
    }),
  );

  assert.equal('limit' in provider!.models['context-only-model'], false);
});

test('normalizes preset variants for openai-compatible providers only', () => {
  const compatibleProvider = extractOpenCodeProviderFromCcSwitch(
    candidate({
      npm: '@ai-sdk/openai-compatible',
      models: { 'gemini-thinking': {} },
    }),
  );
  assert.deepEqual(compatibleProvider?.models['gemini-thinking'].variants, {
    high: { reasoningEffort: 'high' },
  });

  const googleProvider = extractOpenCodeProviderFromCcSwitch(
    candidate({
      npm: '@ai-sdk/google',
      models: { 'gemini-thinking': {} },
    }),
  );
  assert.deepEqual(googleProvider?.models['gemini-thinking'].variants, {
    high: { thinkingConfig: { thinkingLevel: 'high' } },
  });
});

test('accepts an object settingsConfig and rejects malformed or non-provider payloads', () => {
  const provider = extractOpenCodeProviderFromCcSwitch(
    candidate({
      models: {},
      npm: '@ai-sdk/anthropic',
    }),
  );
  assert.deepEqual(provider, { models: {}, npm: '@ai-sdk/anthropic' });

  assert.equal(extractOpenCodeProviderFromCcSwitch(candidate('not json')), null);
  assert.equal(extractOpenCodeProviderFromCcSwitch(candidate('[]')), null);
  assert.equal(extractOpenCodeProviderFromCcSwitch(candidate({})), null);
});
