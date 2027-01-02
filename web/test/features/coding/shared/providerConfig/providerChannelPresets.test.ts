import assert from 'node:assert/strict';
import test from 'node:test';

import {
  CUSTOM_PROVIDER_ENDPOINT_KEY,
  updateGatewayProviderProfiles,
  type GatewayProviderEndpointProfile,
  type GatewayProviderProfile,
} from '../../../../../features/coding/shared/gateway/providerProfiles.ts';
import {
  DEFAULT_CHANNEL_PRESET_TOOL,
  buildChannelPresetOptions,
  buildUniquePresetProviderKey,
  collectChannelPresetModels,
  isGatewayOnlyChannelPreset,
  resolveChannelPresetSelection,
} from '../../../../../features/coding/shared/providerConfig/providerChannelPresets.ts';

const installPresetCatalog = () => {
  updateGatewayProviderProfiles({
    schemaVersion: 1,
    profiles: [
      {
        id: 'deepseek',
        providerType: 'deepseek',
        label: 'DeepSeek',
        tools: {
          codex: {
            defaultEndpointId: 'openai_chat',
            endpoints: [
              {
                id: 'openai_chat',
                label: 'OpenAI Chat',
                apiFormat: 'openai_chat',
                baseUrl: 'https://api.deepseek.com/v1',
                model: 'deepseek-chat',
                modelCatalog: {
                  models: [
                    {
                      model: 'deepseek-chat',
                      displayName: 'DeepSeek Chat',
                      contextWindow: 128000,
                      supportsImage: false,
                    },
                    { model: 'deepseek-reasoner', displayName: 'DeepSeek Reasoner' },
                    { model: 'deepseek-chat', displayName: 'Duplicate Chat' },
                  ],
                },
              },
              {
                id: 'anthropic_messages',
                label: 'Anthropic',
                apiFormat: 'anthropic_messages',
                baseUrl: 'https://api.deepseek.com/anthropic',
              },
            ],
          },
          gemini: {
            defaultEndpointId: 'gemini_openai',
            endpoints: [
              {
                id: 'gemini_openai',
                label: 'Gemini OpenAI',
                apiFormat: 'openai_chat',
                baseUrl: 'https://generativelanguage.googleapis.com/v1beta/openai',
              },
            ],
          },
        },
      },
      {
        id: 'github_copilot',
        providerType: 'github_copilot',
        apiKeyField: 'github_access_token',
        label: 'GitHub Copilot',
        tools: {
          codex: {
            defaultEndpointId: 'openai_chat',
            endpoints: [
              {
                id: 'openai_chat',
                label: 'Copilot Chat',
                apiFormat: 'openai_chat',
                baseUrl: 'https://api.githubcopilot.com',
                apiKeyField: 'github_access_token',
                model: 'gpt-5-mini',
              },
            ],
          },
        },
      },
      {
        id: 'token_channel',
        providerType: 'custom',
        label: 'Token Channel',
        tools: {
          codex: {
            defaultEndpointId: 'chat',
            endpoints: [
              {
                id: 'chat',
                label: 'Chat',
                apiFormat: 'openai_chat',
                baseUrl: 'https://token.example.com/v1',
                apiKeyField: 'github_access_token',
              },
              {
                id: 'responses',
                label: 'Responses',
                apiFormat: 'openai_responses',
                baseUrl: 'https://token.example.com/v1',
              },
            ],
          },
        },
      },
    ],
  });
};

test('buildChannelPresetOptions lists custom first and hides gateway-only channels by default', () => {
  installPresetCatalog();

  assert.equal(DEFAULT_CHANNEL_PRESET_TOOL, 'codex');
  assert.deepEqual(buildChannelPresetOptions('Custom'), [
    { value: CUSTOM_PROVIDER_ENDPOINT_KEY, label: 'Custom' },
    { value: 'deepseek:openai_chat', label: 'DeepSeek / OpenAI Chat' },
    { value: 'deepseek:anthropic_messages', label: 'DeepSeek / Anthropic' },
    { value: 'token_channel:responses', label: 'Token Channel / Responses' },
  ]);
});

test('buildChannelPresetOptions includes gateway-only channels when requested', () => {
  installPresetCatalog();

  const options = buildChannelPresetOptions('自定义', { includeGatewayOnly: true });

  assert.deepEqual(
    options.map((option) => option.value),
    [
      CUSTOM_PROVIDER_ENDPOINT_KEY,
      'deepseek:openai_chat',
      'deepseek:anthropic_messages',
      'github_copilot:openai_chat',
      'token_channel:chat',
      'token_channel:responses',
    ],
  );
});

test('buildChannelPresetOptions applies filterEndpoint and the tool slice', () => {
  installPresetCatalog();

  const filtered = buildChannelPresetOptions('Custom', {
    filterEndpoint: (endpoint, profile) =>
      profile.id === 'deepseek' && endpoint.apiFormat === 'openai_chat',
  });
  assert.deepEqual(
    filtered.map((option) => option.value),
    [CUSTOM_PROVIDER_ENDPOINT_KEY, 'deepseek:openai_chat'],
  );

  const geminiOptions = buildChannelPresetOptions('Custom', { tool: 'gemini' });
  assert.deepEqual(
    geminiOptions.map((option) => option.value),
    [CUSTOM_PROVIDER_ENDPOINT_KEY, 'deepseek:gemini_openai'],
  );
});

test('isGatewayOnlyChannelPreset flags Copilot profiles and GitHub token endpoints', () => {
  const profile = (id: string): GatewayProviderProfile => ({
    id,
    providerType: id,
    label: id,
    tools: {},
  });
  const endpoint = (apiKeyField?: string): GatewayProviderEndpointProfile => ({
    id: 'chat',
    label: 'Chat',
    apiFormat: 'openai_chat',
    baseUrl: 'https://example.com/v1',
    apiKeyField,
  });

  assert.equal(isGatewayOnlyChannelPreset(profile('github_copilot'), endpoint()), true);
  assert.equal(isGatewayOnlyChannelPreset(profile('other'), endpoint('github_access_token')), true);
  assert.equal(isGatewayOnlyChannelPreset(profile('other'), endpoint('x-api-key')), false);
});

test('resolveChannelPresetSelection resolves built-in keys and falls back to custom', () => {
  installPresetCatalog();

  assert.deepEqual(resolveChannelPresetSelection(undefined), {
    isCustom: true,
    endpointKey: CUSTOM_PROVIDER_ENDPOINT_KEY,
  });
  assert.deepEqual(resolveChannelPresetSelection(CUSTOM_PROVIDER_ENDPOINT_KEY), {
    isCustom: true,
    endpointKey: CUSTOM_PROVIDER_ENDPOINT_KEY,
  });

  const explicit = resolveChannelPresetSelection('deepseek:anthropic_messages');
  assert.equal(explicit.isCustom, false);
  assert.equal(explicit.endpointKey, 'deepseek:anthropic_messages');
  assert.equal(explicit.profile?.id, 'deepseek');
  assert.equal(explicit.endpoint?.id, 'anthropic_messages');
  assert.equal(explicit.endpoint?.baseUrl, 'https://api.deepseek.com/anthropic');

  const defaultEndpoint = resolveChannelPresetSelection('deepseek');
  assert.equal(defaultEndpoint.isCustom, false);
  assert.equal(defaultEndpoint.endpoint?.id, 'openai_chat');
  assert.equal(defaultEndpoint.endpointKey, 'deepseek:openai_chat');

  const geminiEndpoint = resolveChannelPresetSelection('deepseek:gemini_openai', 'gemini');
  assert.equal(geminiEndpoint.isCustom, false);
  assert.equal(geminiEndpoint.endpoint?.id, 'gemini_openai');

  assert.deepEqual(resolveChannelPresetSelection('missing:endpoint'), {
    isCustom: true,
    endpointKey: CUSTOM_PROVIDER_ENDPOINT_KEY,
  });
});

test('collectChannelPresetModels reads explicit catalog entries and the endpoint model', () => {
  installPresetCatalog();

  const deepseek = resolveChannelPresetSelection('deepseek:openai_chat').endpoint;
  assert.ok(deepseek);
  assert.deepEqual(collectChannelPresetModels(deepseek), {
    models: [
      {
        id: 'deepseek-chat',
        displayName: 'DeepSeek Chat',
        contextWindow: 128000,
        supportsImage: false,
      },
      { id: 'deepseek-reasoner', displayName: 'DeepSeek Reasoner' },
    ],
    defaultModel: 'deepseek-chat',
  });

  assert.deepEqual(
    collectChannelPresetModels({
      id: 'chat',
      label: 'Chat',
      apiFormat: 'openai_chat',
      baseUrl: 'https://example.com/v1',
      model: 'gpt-5-mini',
    }),
    {
      models: [{ id: 'gpt-5-mini' }],
      defaultModel: 'gpt-5-mini',
    },
  );

  assert.deepEqual(
    collectChannelPresetModels({
      id: 'chat',
      label: 'Chat',
      apiFormat: 'openai_chat',
      baseUrl: 'https://example.com/v1',
      modelCatalog: {
        models: [{ model: 'model-a' }, { model: 'model-b', contextWindow: 64000 }],
      },
    }),
    {
      models: [{ id: 'model-a' }, { id: 'model-b', contextWindow: 64000 }],
      defaultModel: 'model-a',
    },
  );
});

const anthropicProfile: GatewayProviderProfile = {
  id: 'anthropic',
  providerType: 'anthropic',
  label: 'Anthropic',
  tools: {
    claude: {
      defaultEndpointId: 'claude_messages',
      endpoints: [
        {
          id: 'claude_messages',
          label: 'Claude Messages',
          apiFormat: 'anthropic_messages',
          baseUrl: 'https://api.anthropic.com',
          models: {
            primary: 'claude-sonnet-5',
            sonnet: 'claude-sonnet-5',
            opus: 'claude-opus-5',
            haiku: 'claude-haiku-5',
            fable: 'claude-fable-5',
          },
          model: 'claude-sonnet-5',
        },
      ],
    },
    codex: {
      defaultEndpointId: 'anthropic_messages',
      endpoints: [
        {
          id: 'anthropic_messages',
          label: 'Anthropic Messages',
          apiFormat: 'anthropic_messages',
          baseUrl: 'https://api.anthropic.com/v1',
          modelCatalog: {
            models: [
              {
                model: 'claude-sonnet-5',
                displayName: 'Claude Sonnet 5',
                contextWindow: 200000,
                modalities: { input: ['text', 'image'], output: ['text'] },
              },
              { model: 'claude-opus-5', displayName: 'Claude Opus 5' },
            ],
          },
        },
      ],
    },
  },
};

const anthropicEndpoint: GatewayProviderEndpointProfile = {
  id: 'anthropic_messages',
  label: 'Anthropic Messages',
  apiFormat: 'anthropic_messages',
  baseUrl: 'https://api.anthropic.com/v1',
};

test('collectChannelPresetModels derives Anthropic role models from the Claude slice', () => {
  assert.deepEqual(collectChannelPresetModels(anthropicEndpoint, anthropicProfile), {
    models: [
      {
        id: 'claude-sonnet-5',
        displayName: 'Claude Sonnet 5',
        contextWindow: 200000,
        modalities: { input: ['text', 'image'], output: ['text'] },
      },
      { id: 'claude-opus-5', displayName: 'Claude Opus 5' },
      { id: 'claude-haiku-5' },
      { id: 'claude-fable-5' },
    ],
    defaultModel: 'claude-sonnet-5',
  });

  assert.deepEqual(
    collectChannelPresetModels({ ...anthropicEndpoint, apiFormat: 'openai_chat' }, anthropicProfile),
    { models: [], defaultModel: '' },
  );
  assert.deepEqual(collectChannelPresetModels(anthropicEndpoint), { models: [], defaultModel: '' });
});

test('buildUniquePresetProviderKey cleans slugs and resolves collisions', () => {
  assert.equal(buildUniquePresetProviderKey('DeepSeek', 'openai_chat'), 'deepseek');
  assert.equal(buildUniquePresetProviderKey('Grok / xAI', 'openai_chat'), 'grok-xai');
  assert.equal(buildUniquePresetProviderKey('__Oh My Pi__', 'chat'), 'oh-my-pi');
  assert.equal(
    buildUniquePresetProviderKey('deepseek', 'openai_chat', new Set(['other'])),
    'deepseek',
  );

  assert.equal(
    buildUniquePresetProviderKey('deepseek', 'openai_chat', ['deepseek']),
    'deepseek-openai-chat',
  );
  assert.equal(
    buildUniquePresetProviderKey('deepseek', 'anthropic_messages', new Set(['deepseek'])),
    'deepseek-anthropic-messages',
  );
  assert.equal(
    buildUniquePresetProviderKey('deepseek', 'openai_chat', [
      'deepseek',
      'deepseek-openai-chat',
      'deepseek-openai-chat-2',
    ]),
    'deepseek-openai-chat-3',
  );
});
