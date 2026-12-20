/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  AGENT_REASONING_EFFORT_LEVELS,
  agentConnectivityNpmType,
  agentModelNpmType,
  agentModelToFormValues,
  buildAgentProviderConnectivityInfo,
  buildFetchedAgentModel,
  extractAgentPresetReasoningEfforts,
  formValuesToAgentModel,
  mergeFetchedAgentModels,
  normalizeAgentDefaultEffort,
  normalizeAgentReasoningEfforts,
} from '../../../../features/coding/agent_cli/utils/agentModelForm.ts';
import type { PresetModel } from '../../../../constants/presetModels.ts';
import type { AgentModel, AgentProvider } from '../../../../services/pluginAgentsApi.ts';

test('normalizeAgentReasoningEfforts trims, lowercases, filters, dedupes and orders levels', () => {
  assert.deepEqual(AGENT_REASONING_EFFORT_LEVELS, ['low', 'medium', 'high', 'xhigh', 'max']);
  assert.deepEqual(
    normalizeAgentReasoningEfforts([' MAX ', 'low', 'high', 'low', 'minimal', 'nope']),
    ['low', 'high', 'max'],
  );
  assert.deepEqual(normalizeAgentReasoningEfforts(['XHIGH', 'medium', 'xhigh']), ['medium', 'xhigh']);
  assert.deepEqual(normalizeAgentReasoningEfforts(undefined), []);
  assert.deepEqual(normalizeAgentReasoningEfforts(null), []);
  assert.deepEqual(normalizeAgentReasoningEfforts([]), []);
});

test('normalizeAgentDefaultEffort requires a known level and membership when efforts are non-empty', () => {
  assert.equal(normalizeAgentDefaultEffort(' High ', ['low', 'high']), 'high');
  assert.equal(normalizeAgentDefaultEffort('medium', ['low', 'high']), null);
  assert.equal(normalizeAgentDefaultEffort('medium', []), 'medium');
  assert.equal(normalizeAgentDefaultEffort('medium', undefined), 'medium');
  assert.equal(normalizeAgentDefaultEffort('ultra', ['low', 'high']), null);
  assert.equal(normalizeAgentDefaultEffort('', ['low']), null);
  assert.equal(normalizeAgentDefaultEffort(null, ['low']), null);
  assert.equal(normalizeAgentDefaultEffort(undefined, ['low']), null);
});

test('extractAgentPresetReasoningEfforts reads Gemini 4 Neon four-level variants', () => {
  const preset: PresetModel = {
    id: 'gemini-4-neon',
    name: 'Gemini 4 Neon',
    variants: {
      low: { thinkingConfig: { includeThoughts: true, thinkingLevel: 'low' } },
      medium: { thinkingConfig: { includeThoughts: true, thinkingLevel: 'medium' } },
      high: { thinkingConfig: { includeThoughts: true, thinkingLevel: 'high' } },
      xhigh: { thinkingConfig: { includeThoughts: true, thinkingLevel: 'xhigh' } },
    },
  };
  assert.deepEqual(
    extractAgentPresetReasoningEfforts(preset),
    ['low', 'medium', 'high', 'xhigh'],
  );
});

test('extractAgentPresetReasoningEfforts reads Gemini 4 Argon three-level variants', () => {
  const preset: PresetModel = {
    id: 'gemini-4-argon',
    name: 'Gemini 4 Argon',
    variants: {
      high: { thinkingConfig: { includeThoughts: true, thinkingLevel: 'high' } },
      low: { thinkingConfig: { includeThoughts: true, thinkingLevel: 'low' } },
      medium: { thinkingConfig: { includeThoughts: true, thinkingLevel: 'medium' } },
    },
  };
  assert.deepEqual(extractAgentPresetReasoningEfforts(preset), ['low', 'medium', 'high']);
});

test('extractAgentPresetReasoningEfforts returns an empty list without variants', () => {
  assert.deepEqual(extractAgentPresetReasoningEfforts(undefined), []);
  assert.deepEqual(extractAgentPresetReasoningEfforts({ id: 'plain', name: 'Plain' }), []);
  assert.deepEqual(
    extractAgentPresetReasoningEfforts({ id: 'weird', name: 'Weird', variants: { custom: {} } }),
    [],
  );
});

test('agentModelToFormValues maps limits, capabilities and reasoning efforts onto form fields', () => {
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
    reasoningEfforts: [],
    defaultEffort: undefined,
  });
});

test('agentModelToFormValues maps normalized reasoning efforts and default effort', () => {
  const model: AgentModel = {
    id: 'gemini-4-neon',
    name: 'Gemini 4 Neon',
    supportsImages: true,
    supportsThinking: true,
    reasoningEfforts: ['XHIGH', 'low', 'high', 'low', 'unknown'],
    defaultEffort: 'HIGH',
  };
  assert.deepEqual(agentModelToFormValues(model), {
    id: 'gemini-4-neon',
    name: 'Gemini 4 Neon',
    contextLimit: undefined,
    outputLimit: undefined,
    attachment: true,
    reasoning: true,
    reasoningEfforts: ['low', 'high', 'xhigh'],
    defaultEffort: 'high',
  });
});

test('agentModelToFormValues drops an invalid defaultEffort and ignores efforts when thinking is off', () => {
  const invalidDefault = agentModelToFormValues({
    id: 'model-invalid-default',
    name: 'Invalid Default',
    supportsImages: false,
    supportsThinking: true,
    reasoningEfforts: ['low', 'high'],
    defaultEffort: 'max',
  });
  assert.equal(invalidDefault.defaultEffort, undefined);
  assert.deepEqual(invalidDefault.reasoningEfforts, ['low', 'high']);

  const thinkingOff = agentModelToFormValues({
    id: 'model-thinking-off',
    name: 'Thinking Off',
    supportsImages: false,
    supportsThinking: false,
    reasoningEfforts: ['low', 'high'],
    defaultEffort: 'high',
  });
  assert.equal(thinkingOff.reasoning, false);
  assert.deepEqual(thinkingOff.reasoningEfforts, []);
  assert.equal(thinkingOff.defaultEffort, undefined);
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
    reasoningEfforts: [],
    defaultEffort: undefined,
  });
});

test('formValuesToAgentModel trims values and clears reasoning fields when thinking is off', () => {
  const model = formValuesToAgentModel({
    id: '  claude-sonnet-5  ',
    name: '   ',
    contextLimit: 200000,
    outputLimit: 64000,
    attachment: true,
    reasoning: false,
    reasoningEfforts: ['low', 'high'],
    defaultEffort: 'high',
  });
  assert.deepEqual(model, {
    id: 'claude-sonnet-5',
    name: 'claude-sonnet-5',
    maxContextTokens: 200000,
    maxOutputTokens: 64000,
    supportsImages: true,
    supportsThinking: false,
    reasoningEfforts: [],
    defaultEffort: null,
  });
});

test('formValuesToAgentModel normalizes reasoning efforts and default effort when thinking is on', () => {
  const model = formValuesToAgentModel({
    id: 'gemini-4-neon',
    name: 'Gemini 4 Neon',
    reasoning: true,
    reasoningEfforts: ['MAX', 'low', 'high', 'low', 'verbose'],
    defaultEffort: ' HIGH ',
  });
  assert.deepEqual(model, {
    id: 'gemini-4-neon',
    name: 'Gemini 4 Neon',
    maxContextTokens: null,
    maxOutputTokens: null,
    supportsImages: false,
    supportsThinking: true,
    reasoningEfforts: ['low', 'high', 'max'],
    defaultEffort: 'high',
  });
});

test('formValuesToAgentModel clears a default effort outside the selected levels', () => {
  const model = formValuesToAgentModel({
    id: 'gemini-4-argon',
    name: 'Gemini 4 Argon',
    reasoning: true,
    reasoningEfforts: ['low', 'medium', 'high'],
    defaultEffort: 'max',
  });
  assert.equal(model.supportsThinking, true);
  assert.deepEqual(model.reasoningEfforts, ['low', 'medium', 'high']);
  assert.equal(model.defaultEffort, null);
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
    reasoningEfforts: [],
    defaultEffort: null,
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
    reasoningEfforts: [],
    defaultEffort: null,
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
      reasoningEfforts: [],
      defaultEffort: null,
    },
  );
});

test('buildFetchedAgentModel fills reasoning efforts from a matched preset with variants', () => {
  const neonPreset: PresetModel = {
    id: 'gemini-4-neon',
    name: 'Gemini 4 Neon',
    contextLimit: 1048576,
    outputLimit: 65536,
    modalities: { input: ['text', 'image'], output: ['text'] },
    reasoning: true,
    variants: {
      low: { thinkingConfig: { includeThoughts: true, thinkingLevel: 'low' } },
      medium: { thinkingConfig: { includeThoughts: true, thinkingLevel: 'medium' } },
      high: { thinkingConfig: { includeThoughts: true, thinkingLevel: 'high' } },
      xhigh: { thinkingConfig: { includeThoughts: true, thinkingLevel: 'xhigh' } },
    },
  };
  assert.deepEqual(
    buildFetchedAgentModel({ id: 'gemini-4-neon', name: 'Upstream' }, neonPreset),
    {
      id: 'gemini-4-neon',
      name: 'Gemini 4 Neon',
      maxContextTokens: 1048576,
      maxOutputTokens: 65536,
      supportsImages: true,
      supportsThinking: true,
      reasoningEfforts: ['low', 'medium', 'high', 'xhigh'],
      defaultEffort: null,
    },
  );
});

test('buildFetchedAgentModel treats preset variants as thinking support even without the flag', () => {
  const preset: PresetModel = {
    id: 'variant-only',
    name: 'Variant Only',
    variants: {
      high: { thinkingConfig: { thinkingLevel: 'high' } },
      low: { thinkingConfig: { thinkingLevel: 'low' } },
    },
  };
  const model = buildFetchedAgentModel({ id: 'variant-only', name: 'Upstream' }, preset);
  assert.equal(model.supportsThinking, true);
  assert.deepEqual(model.reasoningEfforts, ['low', 'high']);
  assert.equal(model.defaultEffort, null);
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
      reasoningEfforts: [],
      defaultEffort: null,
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
      reasoningEfforts: [],
      defaultEffort: null,
    },
  ]);
});
