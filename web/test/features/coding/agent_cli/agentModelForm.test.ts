/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  agentConnectivityNpmType,
  agentModelNpmType,
  agentModelToFormValues,
  buildAgentProviderConnectivityInfo,
  buildFetchedAgentModel,
  formValuesToAgentModel,
  mergeFetchedAgentModels,
} from '../../../../features/coding/agent_cli/utils/agentModelForm.ts';
import type { AgentModel, AgentProvider } from '../../../../services/pluginAgentsApi.ts';

test('agentModelToFormValues maps limits and capability booleans onto form fields', () => {
  const model: AgentModel = {
    id: 'claude-sonnet-5',
    name: 'Claude Sonnet 5',
    maxContextTokens: 200000,
    maxOutputTokens: 64000,
    supportsImages: true,
    supportsThinking: true,
  };
  assert.deepEqual(agentModelToFormValues(model), {
    id: 'claude-sonnet-5',
    name: 'Claude Sonnet 5',
    contextLimit: 200000,
    outputLimit: 64000,
    attachment: true,
    reasoning: true,
  });
});

test('agentModelToFormValues turns null limits into undefined form values', () => {
  const model: AgentModel = {
    id: 'plain',
    name: 'Plain',
    maxContextTokens: null,
    maxOutputTokens: null,
    supportsImages: false,
    supportsThinking: false,
  };
  assert.deepEqual(agentModelToFormValues(model), {
    id: 'plain',
    name: 'Plain',
    contextLimit: undefined,
    outputLimit: undefined,
    attachment: false,
    reasoning: false,
  });
});

test('formValuesToAgentModel trims values and falls back to the id for an empty name', () => {
  const model = formValuesToAgentModel({
    id: '  claude-sonnet-5  ',
    name: '   ',
    contextLimit: 200000,
    outputLimit: 64000,
    attachment: true,
    reasoning: false,
  });
  assert.deepEqual(model, {
    id: 'claude-sonnet-5',
    name: 'claude-sonnet-5',
    maxContextTokens: 200000,
    maxOutputTokens: 64000,
    supportsImages: true,
    supportsThinking: false,
  });
});

test('formValuesToAgentModel keeps a trimmed name and turns missing values into null/false', () => {
  const model = formValuesToAgentModel({
    id: 'model-a',
    name: '  Model A  ',
    contextLimit: undefined,
    outputLimit: undefined,
    reasoning: undefined,
  });
  assert.deepEqual(model, {
    id: 'model-a',
    name: 'Model A',
    maxContextTokens: null,
    maxOutputTokens: null,
    supportsImages: false,
    supportsThinking: false,
  });
});

test('formValuesToAgentModel tolerates an untouched (undefined) name field', () => {
  // The shared form's `nameRequired={false}` leaves an untouched input
  // undefined, so the mapper must not assume a string.
  const model = formValuesToAgentModel(
    { id: 'model-b' } as Parameters<typeof formValuesToAgentModel>[0],
  );
  assert.deepEqual(model, {
    id: 'model-b',
    name: 'model-b',
    maxContextTokens: null,
    maxOutputTokens: null,
    supportsImages: false,
    supportsThinking: false,
  });
});

test('agentModelNpmType picks the preset catalogue for each API format', () => {
  assert.equal(agentModelNpmType('anthropic'), '@ai-sdk/anthropic');
  assert.equal(agentModelNpmType('gemini'), '@ai-sdk/google');
  assert.equal(agentModelNpmType('openai_chat'), '@ai-sdk/openai');
  assert.equal(agentModelNpmType('openai_responses'), '@ai-sdk/openai');
});

test('agentConnectivityNpmType probes chat completions and Responses on different SDKs', () => {
  assert.equal(agentConnectivityNpmType('anthropic'), '@ai-sdk/anthropic');
  assert.equal(agentConnectivityNpmType('gemini'), '@ai-sdk/google');
  assert.equal(agentConnectivityNpmType('openai_chat'), '@ai-sdk/openai-compatible');
  assert.equal(agentConnectivityNpmType('openai_responses'), '@ai-sdk/openai');
});

const agentProviderFixture: AgentProvider = {
  id: 'provider-1',
  name: 'Example provider',
  baseUrl: 'https://example.com/v1',
  apiKey: 'test-key',
  apiFormat: 'openai_chat',
  defaultModel: 'model-a',
  models: [
    {
      id: 'model-a',
      name: 'Model A',
      maxContextTokens: null,
      maxOutputTokens: null,
      supportsImages: false,
      supportsThinking: false,
    },
  ],
  notes: '',
  isApplied: false,
  isDisabled: false,
  sortIndex: 0,
};

test('buildAgentProviderConnectivityInfo maps an agent provider onto the shared probe input', () => {
  const info = buildAgentProviderConnectivityInfo(agentProviderFixture);
  assert.equal(info.providerId, 'provider-1');
  assert.equal(info.providerName, 'Example provider');
  assert.equal(info.providerConfig.npm, '@ai-sdk/openai-compatible');
  assert.equal(info.providerConfig.options?.baseURL, 'https://example.com/v1');
  assert.equal(info.providerConfig.options?.apiKey, 'test-key');
  assert.deepEqual(Object.keys(info.providerConfig.models), ['model-a']);
  assert.deepEqual(info.modelIds, ['model-a']);
});

test('buildFetchedAgentModel fills limits and capabilities from the matched preset', () => {
  assert.deepEqual(
    buildFetchedAgentModel(
      { id: 'claude-sonnet-5', name: 'Upstream label' },
      {
        id: 'claude-sonnet-5',
        name: 'Claude Sonnet 5',
        contextLimit: 200000,
        outputLimit: 64000,
        modalities: { input: ['text', 'image'], output: ['text'] },
        reasoning: true,
      },
    ),
    {
      id: 'claude-sonnet-5',
      name: 'Claude Sonnet 5',
      maxContextTokens: 200000,
      maxOutputTokens: 64000,
      supportsImages: true,
      supportsThinking: true,
    },
  );
});

test('buildFetchedAgentModel keeps the upstream label and id when no preset matches', () => {
  assert.deepEqual(
    buildFetchedAgentModel({ id: 'custom-model', name: 'Custom Model' }),
    {
      id: 'custom-model',
      name: 'Custom Model',
      maxContextTokens: null,
      maxOutputTokens: null,
      supportsImages: false,
      supportsThinking: false,
    },
  );
});

test('mergeFetchedAgentModels removes missing rows, keeps existing order and skips duplicates', () => {
  const currentModels: AgentModel[] = [
    { ...agentProviderFixture.models[0], name: 'Hand edited A' },
    {
      id: 'model-b',
      name: 'Model B',
      maxContextTokens: 1000,
      maxOutputTokens: 500,
      supportsImages: false,
      supportsThinking: true,
    },
  ];
  const merged = mergeFetchedAgentModels(
    currentModels,
    [
      { id: 'model-b', name: 'Model B upstream' },
      { id: 'model-new', name: 'New model' },
      { id: 'model-new', name: 'Duplicate new model' },
    ],
    ['model-a'],
    'openai_chat',
  );
  assert.deepEqual(merged, [
    {
      id: 'model-b',
      name: 'Model B',
      maxContextTokens: 1000,
      maxOutputTokens: 500,
      supportsImages: false,
      supportsThinking: true,
    },
    {
      id: 'model-new',
      name: 'New model',
      maxContextTokens: null,
      maxOutputTokens: null,
      supportsImages: false,
      supportsThinking: false,
    },
  ]);
});
