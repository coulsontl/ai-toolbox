/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  MODELS_DEV_CATALOG_MODELS,
  findPresetModelById,
  getModelsDevCatalogModels,
  getModelsDevCatalogStatus,
  getPresetModelsVersion,
  searchCatalogPresetModels,
  subscribePresetModels,
  updateModelsDevCatalog,
  updatePresetModels,
  type ModelsDevCatalogPayload,
  type ModelsDevCatalogStatus,
} from '../../constants/presetModels.ts';

const baseStatus: ModelsDevCatalogStatus = {
  source: 'cache',
  updatedAt: '2026-12-16T00:00:00Z',
  providerCount: 1,
  modelCount: 1,
};

const setCatalog = (
  models: ModelsDevCatalogPayload['models'],
  statusOverrides: Partial<ModelsDevCatalogStatus> = {},
) => {
  updateModelsDevCatalog({
    status: {
      ...baseStatus,
      modelCount: models.length,
      ...statusOverrides,
    },
    models,
  });
};

test('curated presets take precedence over models.dev catalog entries', () => {
  updatePresetModels({
    '@ai-sdk/openai': [{ id: 'shared-model', name: 'Curated OpenAI' }],
    '@ai-sdk/anthropic': [{ id: 'shared-model', name: 'Curated Anthropic' }],
  });
  setCatalog([
    {
      id: 'shared-model',
      name: 'Catalog Shared',
      npm: '@ai-sdk/openai',
      providerId: 'openai',
    },
  ]);

  assert.equal(findPresetModelById('shared-model', '@ai-sdk/anthropic')?.name, 'Curated Anthropic');
  assert.equal(findPresetModelById('SHARED-MODEL', '@ai-sdk/openai')?.name, 'Curated OpenAI');
  assert.equal(findPresetModelById('shared-model')?.name, 'Curated OpenAI');
});

test('L2 fallback matches case-insensitively and prefers the requested npm', () => {
  updatePresetModels({
    '@ai-sdk/openai': [{ id: 'gpt-4.1', name: 'GPT-4.1' }],
  });
  setCatalog([
    {
      id: 'Claude-Opus-X',
      name: 'Claude Opus X',
      npm: '@ai-sdk/openai',
      providerId: 'openai',
      contextLimit: 200_000,
    },
    {
      id: 'claude-opus-x',
      name: 'Claude Opus X (Anthropic)',
      npm: '@ai-sdk/anthropic',
      providerId: 'anthropic',
      contextLimit: 1_000_000,
    },
  ]);

  const firstMatch = findPresetModelById('  CLAUDE-OPUS-X ');
  assert.equal(firstMatch?.name, 'Claude Opus X');
  // The original preset id casing is returned untouched.
  assert.equal(firstMatch?.id, 'Claude-Opus-X');

  assert.equal(
    findPresetModelById('claude-opus-x', '@ai-sdk/anthropic')?.name,
    'Claude Opus X (Anthropic)',
  );
  assert.equal(
    findPresetModelById('claude-opus-x', '@ai-sdk/google')?.name,
    'Claude Opus X',
  );
  assert.equal(findPresetModelById('missing-model'), undefined);
});

test('searchCatalogPresetModels prioritizes curated presets, dedupes and ranks catalog matches', () => {
  updatePresetModels({
    '@ai-sdk/openai': [
      { id: 'alpha-primary', name: 'Alpha Primary' },
      { id: 'alpha-shared', name: 'Curated Shared' },
    ],
    '@ai-sdk/anthropic': [
      { id: 'ALPHA-SHARED', name: 'Curated Shared Duplicate' },
      { id: 'alpha-other', name: 'Alpha Other' },
    ],
  });
  setCatalog([
    {
      id: 'alpha-shared',
      name: 'Catalog Shared',
      npm: '@ai-sdk/openai',
      providerId: 'openai',
    },
    {
      id: 'beta-sub',
      name: 'Model Alpha Substring',
      npm: '@ai-sdk/openai',
      providerId: 'provider-x',
    },
    {
      id: 'alpha-prefix-openai',
      name: 'Zeta Prefix',
      npm: '@ai-sdk/openai',
      providerId: 'openai',
    },
    {
      id: 'alpha-prefix-other',
      name: 'Zeta Prefix Other',
      npm: '@ai-sdk/anthropic',
      providerId: 'anthropic',
    },
    {
      id: 'other-id',
      name: 'Other',
      npm: '@ai-sdk/openai',
      providerId: 'alpha-provider',
    },
  ]);

  const results = searchCatalogPresetModels('ALPHA', '@ai-sdk/openai');
  assert.deepEqual(
    results.map((preset) => preset.id),
    [
      'alpha-primary',
      'alpha-shared',
      'alpha-other',
      'alpha-prefix-openai',
      'other-id',
      'alpha-prefix-other',
      'beta-sub',
    ],
  );
  // L1 entry wins over the catalog duplicate with the same lowercase id.
  assert.equal(results[1].name, 'Curated Shared');

  assert.deepEqual(
    searchCatalogPresetModels('alpha', '@ai-sdk/openai', 2).map((preset) => preset.id),
    ['alpha-primary', 'alpha-shared'],
  );
  assert.deepEqual(searchCatalogPresetModels('   '), []);
});

test('updateModelsDevCatalog notifies subscribers and ignores invalid payloads', () => {
  updatePresetModels({
    '@ai-sdk/openai': [{ id: 'gpt-4.1', name: 'GPT-4.1' }],
  });
  setCatalog(
    [
      {
        id: 'model-a',
        name: 'Model A',
        npm: '@ai-sdk/openai',
        providerId: 'openai',
        contextLimit: 128_000,
      },
    ],
    { providerCount: 3 },
  );

  const catalogReference = MODELS_DEV_CATALOG_MODELS;
  const versionAfterValidLoad = getPresetModelsVersion();
  assert.equal(getModelsDevCatalogStatus()?.providerCount, 3);
  assert.equal(getModelsDevCatalogStatus()?.modelCount, 1);
  assert.equal(getModelsDevCatalogModels(), catalogReference);

  let notifications = 0;
  const unsubscribe = subscribePresetModels(() => {
    notifications += 1;
  });
  try {
    const nextPayload: ModelsDevCatalogPayload = {
      status: {
        source: 'cache',
        updatedAt: '2026-12-16T01:00:00Z',
        providerCount: 2,
        modelCount: 2,
      },
      models: [
        { id: 'model-a', name: 'Model A', npm: '@ai-sdk/openai', providerId: 'openai' },
        { id: 'model-b', name: 'Model B', npm: '@ai-sdk/anthropic', providerId: 'anthropic' },
      ],
    };
    updateModelsDevCatalog(nextPayload);

    assert.equal(notifications, 1);
    assert.equal(getPresetModelsVersion(), versionAfterValidLoad + 1);
    // The exported array is updated in place so existing imports stay valid.
    assert.equal(MODELS_DEV_CATALOG_MODELS, catalogReference);
    assert.deepEqual(MODELS_DEV_CATALOG_MODELS.map((model) => model.id), ['model-a', 'model-b']);
    assert.equal(findPresetModelById('model-b')?.name, 'Model B');

    const versionBeforeInvalid = getPresetModelsVersion();
    updateModelsDevCatalog(null);
    updateModelsDevCatalog(undefined);
    updateModelsDevCatalog({} as ModelsDevCatalogPayload);
    updateModelsDevCatalog({ status: nextPayload.status, models: [] });
    updateModelsDevCatalog({
      status: nextPayload.status,
      models: [{ id: 'broken' } as never],
    });

    assert.equal(notifications, 1);
    assert.equal(getPresetModelsVersion(), versionBeforeInvalid);
    assert.deepEqual(MODELS_DEV_CATALOG_MODELS.map((model) => model.id), ['model-a', 'model-b']);
    assert.equal(getModelsDevCatalogStatus()?.providerCount, 2);
  } finally {
    unsubscribe();
  }
});
