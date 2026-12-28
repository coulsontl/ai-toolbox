/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  findPresetModelById,
  updateModelsDevCatalog,
  type PresetModel,
} from '../../../../../constants/presetModels.ts';
import {
  buildFetchedPiModel,
  buildPiModelFromPreset,
  piApiToSdkName,
} from '../../../../../features/coding/pi/utils/piFetchedModels.ts';

const minimaxPreset: PresetModel = {
  id: 'MiniMax-M3',
  name: 'MiniMax M3',
  contextLimit: 204800,
  outputLimit: 131072,
  reasoning: true,
  modalities: { input: ['text', 'image'], output: ['text'] },
  cost: {
    input: 0.3,
    output: 1.2,
    cacheRead: 0.03,
    cacheWrite: 0.375,
  },
};

test('buildPiModelFromPreset keeps the provided model id casing', () => {
  const model = buildPiModelFromPreset(minimaxPreset, 'minimax-m3', 'minimax-m3');

  assert.equal(model.id, 'minimax-m3');
  assert.equal(model.name, 'MiniMax M3');
  assert.equal(model.contextWindow, 204800);
  assert.equal(model.maxTokens, 131072);
  assert.equal(model.reasoning, true);
  assert.deepEqual(model.input, ['text', 'image']);
  assert.deepEqual(model.cost, {
    input: 0.3,
    output: 1.2,
    cacheRead: 0.03,
    cacheWrite: 0.375,
  });
});

test('buildFetchedPiModel preserves upstream id when preset matches case-insensitively', () => {
  const model = buildFetchedPiModel(
    { id: 'minimax-m3', name: 'upstream-name' },
    minimaxPreset,
  );

  assert.equal(model.id, 'minimax-m3');
  assert.equal(model.name, 'MiniMax M3');
  assert.equal(model.contextWindow, 204800);
});

test('buildFetchedPiModel falls back to upstream fields without preset', () => {
  const model = buildFetchedPiModel(
    { id: 'custom-model', name: 'Custom Model' },
  );

  assert.deepEqual(model, {
    id: 'custom-model',
    name: 'Custom Model',
  });
});

test('piApiToSdkName maps known Pi APIs', () => {
  assert.equal(piApiToSdkName('anthropic-messages'), '@ai-sdk/anthropic');
  assert.equal(piApiToSdkName('google-generative-ai'), '@ai-sdk/google');
  assert.equal(piApiToSdkName('openai-completions'), '@ai-sdk/openai-compatible');
});

const thinkingPreset: PresetModel = {
  id: 'deepseek-reasoner',
  name: 'DeepSeek Reasoner',
  variants: {
    low: { reasoningEffort: 'low' },
    high: { reasoningEffort: 'high' },
    max: { reasoningEffort: 'max' },
  },
};

test('buildFetchedPiModel drops null thinking levels from preset variants', () => {
  const model = buildFetchedPiModel(
    { id: 'deepseek-reasoner', name: 'DeepSeek Reasoner' },
    thinkingPreset,
  );

  assert.deepEqual(model.thinkingLevelMap, { low: 'low', high: 'high', max: 'max' });
});

test('buildFetchedPiModel omits thinkingLevelMap when preset has no variants', () => {
  const model = buildFetchedPiModel(
    { id: 'minimax-m3' },
    minimaxPreset,
  );

  assert.equal('thinkingLevelMap' in model, false);
});

test('buildFetchedPiModel fills a missing L2 cacheWrite rate with 0', () => {
  updateModelsDevCatalog({
    status: {
      source: 'cache',
      updatedAt: '2026-12-16T00:00:00Z',
      providerCount: 1,
      modelCount: 1,
    },
    models: [
      {
        id: 'l2-missing-cache-write',
        name: 'L2 Missing Cache Write',
        npm: '@ai-sdk/anthropic',
        providerId: 'anthropic',
        cost: { input: 0.3, output: 1.2, cacheRead: 0.03 },
      },
    ],
  });

  const preset = findPresetModelById('l2-missing-cache-write', '@ai-sdk/anthropic');
  const model = buildFetchedPiModel({ id: 'l2-missing-cache-write' }, preset);

  assert.deepEqual(model.cost, {
    input: 0.3,
    output: 1.2,
    cacheRead: 0.03,
    cacheWrite: 0,
  });
});
