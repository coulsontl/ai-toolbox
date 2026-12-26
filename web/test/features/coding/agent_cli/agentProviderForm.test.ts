/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  AGENT_PROVIDER_PROFILE_TOOL,
  buildPresetAgentModels,
  gatewayApiFormatToAgentApiFormat,
  resolveAgentProviderProfileSelection,
} from '../../../../features/coding/agent_cli/utils/agentProviderForm.ts';
import {
  CUSTOM_PROVIDER_ENDPOINT_KEY,
  CUSTOM_PROVIDER_PROFILE_ID,
  updateGatewayProviderProfiles,
  type GatewayProviderEndpointProfile,
  type GatewayProviderProfile,
} from '../../../../features/coding/shared/gateway/providerProfiles.ts';
import { updatePresetModels } from '../../../../constants/presetModels.ts';

test('gatewayApiFormatToAgentApiFormat maps each gateway protocol and falls back', () => {
  assert.equal(gatewayApiFormatToAgentApiFormat('anthropic_messages'), 'anthropic');
  assert.equal(gatewayApiFormatToAgentApiFormat('anthropic'), 'anthropic');
  assert.equal(gatewayApiFormatToAgentApiFormat('claude'), 'anthropic');
  assert.equal(gatewayApiFormatToAgentApiFormat('gemini_native'), 'gemini');
  assert.equal(gatewayApiFormatToAgentApiFormat('gemini'), 'gemini');
  assert.equal(gatewayApiFormatToAgentApiFormat('openai_responses'), 'openai_responses');
  assert.equal(gatewayApiFormatToAgentApiFormat('responses'), 'openai_responses');
  assert.equal(gatewayApiFormatToAgentApiFormat('openai_chat'), 'openai_chat');
  assert.equal(gatewayApiFormatToAgentApiFormat('chat'), 'openai_chat');

  assert.equal(gatewayApiFormatToAgentApiFormat(undefined), 'openai_chat');
  assert.equal(gatewayApiFormatToAgentApiFormat(null), 'openai_chat');
  assert.equal(gatewayApiFormatToAgentApiFormat(''), 'openai_chat');
  assert.equal(gatewayApiFormatToAgentApiFormat('something_else'), 'openai_chat');

  assert.equal(
    gatewayApiFormatToAgentApiFormat('something_else', 'openai_responses'),
    'openai_responses',
  );
  assert.equal(
    gatewayApiFormatToAgentApiFormat('anthropic_messages', 'openai_responses'),
    'anthropic',
  );
});

test('buildPresetAgentModels combines catalog entries, endpoint model and preset metadata', () => {
  updatePresetModels({
    '@ai-sdk/anthropic': [
      {
        id: 'claude-test-model',
        name: 'Claude Preset Name',
        contextLimit: 200000,
        outputLimit: 64000,
        modalities: { input: ['text', 'image'], output: ['text'] },
        reasoning: true,
        variants: {
          high: { reasoningEffort: 'high' },
          low: { reasoningEffort: 'low' },
        },
      },
      {
        id: 'claude-preset-only',
        name: 'Preset Only Name',
        contextLimit: 128000,
        outputLimit: 32000,
        modalities: { input: ['text', 'image'], output: ['text'] },
        reasoning: true,
      },
    ],
  });

  const endpoint: GatewayProviderEndpointProfile = {
    id: 'anthropic_messages',
    label: 'Anthropic Messages',
    apiFormat: 'anthropic_messages',
    baseUrl: 'https://api.example.com/anthropic',
    model: 'claude-endpoint-model',
    modelCatalog: {
      models: [
        {
          model: 'claude-test-model',
          displayName: 'Catalog Display',
          contextWindow: 1000000,
          // Explicit catalog modalities override the preset's image support.
          modalities: { input: ['text'] },
        },
        { model: '   ' },
        { model: 'claude-test-model', displayName: 'Duplicate' },
        { model: 'claude-preset-only' },
        { model: 'vision-model', vision: true },
        { model: 'attachment-model', attachment: false },
      ],
    },
  };

  const { models, defaultModel } = buildPresetAgentModels(endpoint, 'anthropic');

  assert.deepEqual(
    models.map((model) => model.id),
    [
      'claude-test-model',
      'claude-preset-only',
      'vision-model',
      'attachment-model',
      'claude-endpoint-model',
    ],
  );
  assert.equal(defaultModel, 'claude-endpoint-model');

  assert.deepEqual(models[0], {
    id: 'claude-test-model',
    name: 'Catalog Display',
    maxContextTokens: 1000000,
    maxOutputTokens: 64000,
    supportsImages: false,
    supportsThinking: true,
    reasoningEfforts: ['low', 'high'],
    defaultEffort: null,
  });

  assert.deepEqual(models[1], {
    id: 'claude-preset-only',
    name: 'Preset Only Name',
    maxContextTokens: 128000,
    maxOutputTokens: 32000,
    supportsImages: true,
    supportsThinking: true,
    reasoningEfforts: [],
    defaultEffort: null,
  });

  assert.deepEqual(models[2], {
    id: 'vision-model',
    name: 'vision-model',
    maxContextTokens: null,
    maxOutputTokens: null,
    supportsImages: true,
    supportsThinking: false,
    reasoningEfforts: [],
    defaultEffort: null,
  });

  assert.equal(models[3]?.supportsImages, false);

  assert.deepEqual(models[4], {
    id: 'claude-endpoint-model',
    name: 'claude-endpoint-model',
    maxContextTokens: null,
    maxOutputTokens: null,
    supportsImages: false,
    supportsThinking: false,
    reasoningEfforts: [],
    defaultEffort: null,
  });
});

test('buildPresetAgentModels picks the default model and looks up presets by apiFormat npm type', () => {
  updatePresetModels({
    '@ai-sdk/google': [
      {
        id: 'shared-model',
        name: 'Google Preset',
        contextLimit: 111,
        outputLimit: 22,
        modalities: { input: ['text', 'image'], output: ['text'] },
      },
    ],
    '@ai-sdk/openai': [
      {
        id: 'shared-model',
        name: 'OpenAI Preset',
        contextLimit: 333,
        outputLimit: 44,
        modalities: { input: ['text'], output: ['text'] },
      },
    ],
  });

  const catalogOnly: GatewayProviderEndpointProfile = {
    id: 'gemini_native',
    label: 'Gemini Native',
    apiFormat: 'gemini_native',
    baseUrl: 'https://api.example.com/gemini',
    modelCatalog: {
      models: [
        { model: 'shared-model' },
        { model: 'second-model', supportsImage: true },
      ],
    },
  };

  const catalogResult = buildPresetAgentModels(catalogOnly, 'gemini');
  assert.equal(catalogResult.defaultModel, 'shared-model');
  assert.equal(catalogResult.models[0]?.name, 'Google Preset');
  assert.equal(catalogResult.models[0]?.maxContextTokens, 111);
  assert.equal(catalogResult.models[0]?.maxOutputTokens, 22);
  assert.equal(catalogResult.models[0]?.supportsImages, true);
  assert.equal(catalogResult.models[1]?.supportsImages, true);

  const endpointModelOnly: GatewayProviderEndpointProfile = {
    id: 'chat',
    label: 'Chat',
    apiFormat: 'openai_chat',
    baseUrl: 'https://api.example.com/v1',
    model: 'shared-model',
  };
  const endpointModelResult = buildPresetAgentModels(endpointModelOnly, 'openai_chat');
  assert.equal(endpointModelResult.defaultModel, 'shared-model');
  assert.equal(endpointModelResult.models.length, 1);
  assert.equal(endpointModelResult.models[0]?.name, 'OpenAI Preset');
  assert.equal(endpointModelResult.models[0]?.maxContextTokens, 333);
  assert.equal(endpointModelResult.models[0]?.supportsImages, false);

  const emptyEndpoint: GatewayProviderEndpointProfile = {
    id: 'empty',
    label: 'Empty',
    apiFormat: 'openai_chat',
    baseUrl: 'https://api.example.com/v1',
  };
  assert.deepEqual(buildPresetAgentModels(emptyEndpoint, 'openai_chat'), {
    models: [],
    defaultModel: '',
  });
});

test('buildPresetAgentModels derives Anthropic models from Claude role defaults and sibling catalog metadata', () => {
  updatePresetModels({
    '@ai-sdk/anthropic': [
      {
        id: 'claude-sonnet-derived',
        name: 'Preset Sonnet',
        contextLimit: 200000,
        outputLimit: 64000,
        modalities: { input: ['text', 'image'], output: ['text'] },
        reasoning: true,
        variants: {
          high: { reasoningEffort: 'high' },
          low: { reasoningEffort: 'low' },
        },
      },
    ],
  });

  const profile: GatewayProviderProfile = {
    id: 'demo_profile',
    providerType: 'demo',
    label: 'Demo',
    tools: {
      claude: {
        defaultEndpointId: 'anthropic',
        endpoints: [
          {
            id: 'secondary',
            label: 'Secondary',
            apiFormat: 'anthropic',
            baseUrl: 'https://api.demo.example/secondary',
            models: { primary: 'should-not-be-used' },
          },
          {
            id: 'anthropic',
            label: 'Anthropic',
            apiFormat: 'anthropic',
            baseUrl: 'https://api.demo.example/anthropic',
            models: {
              primary: 'derived-primary',
              sonnet: 'claude-sonnet-derived',
              opus: 'derived-primary',
              haiku: 'claude-haiku-derived',
              fable: 'claude-fable-derived',
            },
          },
        ],
      },
      gemini: {
        defaultEndpointId: 'openai_chat',
        endpoints: [
          {
            id: 'openai_chat',
            label: 'Chat',
            apiFormat: 'openai_chat',
            baseUrl: 'https://api.demo.example/v1',
            modelCatalog: {
              models: [
                {
                  model: 'derived-primary',
                  displayName: 'Derived Primary Display',
                  contextWindow: 1000000,
                  supportsImage: false,
                },
                {
                  model: 'claude-haiku-derived',
                  displayName: 'Haiku Sibling',
                  contextWindow: 500000,
                },
              ],
            },
          },
        ],
      },
    },
  };

  const endpoint: GatewayProviderEndpointProfile = {
    id: 'anthropic_messages',
    label: 'Anthropic',
    apiFormat: 'anthropic_messages',
    baseUrl: 'https://api.demo.example/anthropic',
  };

  const { models, defaultModel } = buildPresetAgentModels(endpoint, 'anthropic', profile);

  assert.deepEqual(
    models.map((model) => model.id),
    [
      'derived-primary',
      'claude-sonnet-derived',
      'claude-haiku-derived',
      'claude-fable-derived',
    ],
  );
  assert.equal(defaultModel, 'derived-primary');

  assert.deepEqual(models[0], {
    id: 'derived-primary',
    name: 'Derived Primary Display',
    maxContextTokens: 1000000,
    maxOutputTokens: null,
    supportsImages: false,
    supportsThinking: false,
    reasoningEfforts: [],
    defaultEffort: null,
  });

  assert.deepEqual(models[1], {
    id: 'claude-sonnet-derived',
    name: 'Preset Sonnet',
    maxContextTokens: 200000,
    maxOutputTokens: 64000,
    supportsImages: true,
    supportsThinking: true,
    reasoningEfforts: ['low', 'high'],
    defaultEffort: null,
  });

  assert.equal(models[2]?.name, 'Haiku Sibling');
  assert.equal(models[2]?.maxContextTokens, 500000);
  assert.equal(models[2]?.supportsImages, false);

  assert.equal(models[3]?.name, 'claude-fable-derived');
});

test('buildPresetAgentModels falls back to the first Claude endpoint with role models', () => {
  updatePresetModels({ '@ai-sdk/anthropic': [] });

  const profile: GatewayProviderProfile = {
    id: 'fallback_profile',
    providerType: 'demo',
    label: 'Demo',
    tools: {
      claude: {
        defaultEndpointId: 'missing',
        endpoints: [
          {
            id: 'empty',
            label: 'Empty',
            apiFormat: 'anthropic',
            baseUrl: 'https://api.demo.example/empty',
            models: {},
          },
          {
            id: 'roles',
            label: 'Roles',
            apiFormat: 'anthropic',
            baseUrl: 'https://api.demo.example/roles',
            models: { primary: 'fallback-primary', haiku: 'fallback-haiku' },
          },
        ],
      },
    },
  };

  const endpoint: GatewayProviderEndpointProfile = {
    id: 'anthropic_messages',
    label: 'Anthropic',
    apiFormat: 'anthropic_messages',
    baseUrl: 'https://api.demo.example/anthropic',
  };

  const { models, defaultModel } = buildPresetAgentModels(endpoint, 'anthropic', profile);
  assert.deepEqual(models.map((model) => model.id), ['fallback-primary', 'fallback-haiku']);
  assert.equal(defaultModel, 'fallback-primary');
});

test('resolveAgentProviderProfileSelection restores only explicit gatewayProfile references', () => {
  assert.equal(AGENT_PROVIDER_PROFILE_TOOL, 'codex');

  updateGatewayProviderProfiles({
    schemaVersion: 1,
    profiles: [
      {
        id: 'anthropic',
        providerType: 'anthropic',
        label: 'Anthropic',
        tools: {
          codex: {
            defaultEndpointId: 'messages',
            endpoints: [
              {
                id: 'messages',
                label: 'Anthropic Messages',
                apiFormat: 'anthropic_messages',
                baseUrl: 'https://api.anthropic.com',
              },
            ],
          },
        },
      },
    ],
  });

  const resolved = resolveAgentProviderProfileSelection({
    gatewayProfile: {
      tool: 'codex',
      profileId: 'anthropic',
      endpointId: 'messages',
    },
    pluginProvider: { pluginSpec: 'demo', providerId: 'p1' },
  });
  assert.equal(resolved.providerProfileId, 'anthropic');
  assert.equal(resolved.providerEndpointId, 'messages');
  assert.equal(resolved.endpointKey, 'anthropic:messages');
  assert.equal(resolved.endpoint?.id, 'messages');
  assert.equal(resolved.profile?.id, 'anthropic');

  // A reference without `tool` falls back to the agent profile tool.
  const withoutTool = resolveAgentProviderProfileSelection({
    gatewayProfile: { profileId: 'anthropic', endpointId: 'messages' },
  });
  assert.equal(withoutTool.endpointKey, 'anthropic:messages');

  const customSelection = {
    providerProfileId: CUSTOM_PROVIDER_PROFILE_ID,
    providerEndpointId: undefined,
    endpointKey: CUSTOM_PROVIDER_ENDPOINT_KEY,
  };
  assert.deepEqual(resolveAgentProviderProfileSelection(undefined), customSelection);
  assert.deepEqual(resolveAgentProviderProfileSelection(null), customSelection);
  assert.deepEqual(resolveAgentProviderProfileSelection({}), customSelection);

  // Legacy `providerType` + `apiFormat` fields never imply a built-in channel.
  assert.deepEqual(
    resolveAgentProviderProfileSelection({
      providerType: 'anthropic',
      apiFormat: 'anthropic_messages',
    }),
    customSelection,
  );

  // Unknown references also fall back to custom.
  assert.deepEqual(
    resolveAgentProviderProfileSelection({
      gatewayProfile: {
        tool: 'codex',
        profileId: 'anthropic',
        endpointId: 'missing-endpoint',
      },
    }),
    customSelection,
  );
});
