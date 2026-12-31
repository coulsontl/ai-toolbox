/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  agentProviderNeedsGatewayProxy,
  hasNonV1VersionPathSegment,
  isGatewayRequiredProfile,
  isRawFullUrlProvider,
} from '../../../../../features/coding/agent_cli/utils/agentGatewayProxyNeed.ts';
import type { AgentProvider } from '../../../../../services/pluginAgentsApi.ts';

/**
 * One predicate decides whether a plugin CLI row can be applied directly.
 * `gateway_only` always needs the gateway; `single_active` needs it only when
 * the row is plugin-backed or its API format differs from the manifest
 * protocol. The vendor protocols are compared after the shared normalizer
 * (`chat` ≡ `openai_chat`, `responses` ≡ `openai_responses`, …).
 */
const buildProvider = (overrides: Partial<AgentProvider> = {}): AgentProvider => ({
  id: 'provider-1',
  name: 'Provider 1',
  baseUrl: 'https://api.example.com/v1',
  apiKey: 'sk-test',
  apiFormat: 'openai_chat',
  defaultModel: 'model-a',
  models: [],
  notes: '',
  isApplied: false,
  isDisabled: false,
  sortIndex: 0,
  createdAt: '2026-01-01T00:00:00.000Z',
  updatedAt: '2026-01-01T00:00:00.000Z',
  ...overrides,
});

test('gateway_only always needs the gateway, even for a matching protocol', () => {
  assert.equal(
    agentProviderNeedsGatewayProxy(buildProvider({ apiFormat: 'openai_chat' }), 'gateway_only', 'chat'),
    true,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(buildProvider({ apiFormat: 'anthropic' }), 'gateway_only', 'anthropic'),
    true,
  );
});

test('single_active with a matching protocol can be applied directly', () => {
  assert.equal(
    agentProviderNeedsGatewayProxy(buildProvider({ apiFormat: 'openai_chat' }), 'single_active', 'chat'),
    false,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(buildProvider({ apiFormat: 'openai_responses' }), 'single_active', 'responses'),
    false,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(buildProvider({ apiFormat: 'anthropic' }), 'single_active', 'anthropic'),
    false,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(buildProvider({ apiFormat: 'gemini' }), 'single_active', 'gemini'),
    false,
  );
});

test('single_active with a protocol mismatch has to go through the gateway', () => {
  assert.equal(
    agentProviderNeedsGatewayProxy(buildProvider({ apiFormat: 'openai_chat' }), 'single_active', 'responses'),
    true,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(buildProvider({ apiFormat: 'anthropic' }), 'single_active', 'chat'),
    true,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(buildProvider({ apiFormat: 'gemini' }), 'single_active', 'anthropic'),
    true,
  );
});

test('a plugin-center row always needs the gateway', () => {
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({ apiFormat: 'openai_chat', pluginProviderId: 'plugin-row-1' }),
      'single_active',
      'chat',
    ),
    true,
  );
});

test('an endpoint written by the gateway plugin bridge needs the gateway', () => {
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({
        apiFormat: 'openai_chat',
        baseUrl: 'http://127.0.0.1:37124/plugin/provider-1/v1',
      }),
      'single_active',
      'chat',
    ),
    true,
  );
});

test('a remote AI Toolbox plugin URL is not treated as the local gateway', () => {
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({
        apiFormat: 'gemini',
        baseUrl: 'http://192.0.2.10:37123/plugin/model-router',
      }),
      'single_active',
      'gemini',
    ),
    false,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({
        apiFormat: 'openai_chat',
        baseUrl: 'http://192.0.2.10:37123/plugin/model-router',
      }),
      'single_active',
      'chat',
    ),
    false,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({
        apiFormat: 'gemini',
        baseUrl: 'http://192.0.2.10:37123/plugin/model-router',
      }),
      'single_active',
      'chat',
    ),
    true,
  );
});

test('root-compat local root endpoints need the gateway only when root compat is enabled', () => {
  const rootCompatProvider = buildProvider({
    apiFormat: 'openai_chat',
    baseUrl: 'http://127.0.0.1:37123/v1',
  });
  assert.equal(
    agentProviderNeedsGatewayProxy(rootCompatProvider, 'single_active', 'chat'),
    false,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(rootCompatProvider, 'single_active', 'chat', false),
    false,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(rootCompatProvider, 'single_active', 'chat', true),
    true,
  );
});

test('an unknown provider API format fails safe to the gateway', () => {
  // The backend's `agent_provider_needs_gateway` treats an unrecognized format
  // as "cannot project directly" (and refuses a forced direct restore), so the
  // card must not offer a direct action for it.
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({ apiFormat: 'not-a-protocol' as AgentProvider['apiFormat'] }),
      'single_active',
      'chat',
    ),
    true,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({ apiFormat: '' as AgentProvider['apiFormat'] }),
      'single_active',
      'chat',
    ),
    true,
  );
});

test('an unknown gateway protocol fails safe to the gateway', () => {
  assert.equal(
    agentProviderNeedsGatewayProxy(buildProvider({ apiFormat: 'openai_chat' }), 'single_active', ''),
    true,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({ apiFormat: 'openai_chat' }),
      'single_active',
      'not-a-protocol',
    ),
    true,
  );
});

test('isGatewayRequiredProfile reads explicit references and legacy provider types', () => {
  assert.equal(isGatewayRequiredProfile(undefined), false);
  assert.equal(isGatewayRequiredProfile(null), false);
  assert.equal(isGatewayRequiredProfile({}), false);
  assert.equal(
    isGatewayRequiredProfile({ gatewayProfile: { profileId: 'github_copilot' } }),
    true,
  );
  assert.equal(
    isGatewayRequiredProfile({ gatewayProfile: { profileId: ' GitHub_Copilot ' } }),
    true,
  );
  assert.equal(
    isGatewayRequiredProfile({ gateway_profile: { profile_id: 'github_copilot' } }),
    true,
  );
  assert.equal(isGatewayRequiredProfile({ gatewayProfile: { profileId: 'deepseek' } }), false);
  assert.equal(isGatewayRequiredProfile({ providerType: 'github_copilot' }), true);
  assert.equal(isGatewayRequiredProfile({ provider_type: ' GitHub_Copilot ' }), true);
  assert.equal(isGatewayRequiredProfile({ providerType: 'openai' }), false);
});

test('hasNonV1VersionPathSegment detects non-v1 version path tails only', () => {
  assert.equal(hasNonV1VersionPathSegment('https://open.bigmodel.cn/api/coding/paas/v4'), true);
  assert.equal(hasNonV1VersionPathSegment('https://open.bigmodel.cn/api/coding/paas/v4/'), true);
  assert.equal(hasNonV1VersionPathSegment('https://api.example.com/v2?x=1#hash'), true);
  assert.equal(hasNonV1VersionPathSegment('https://api.example.com/v10'), true);
  assert.equal(hasNonV1VersionPathSegment('https://api.example.com/v1'), false);
  assert.equal(hasNonV1VersionPathSegment('https://api.example.com/v1/'), false);
  assert.equal(hasNonV1VersionPathSegment('https://api.example.com/v2ray'), false);
  assert.equal(hasNonV1VersionPathSegment('https://api.example.com'), false);
  assert.equal(hasNonV1VersionPathSegment('https://v2ray.example.com/v1'), false);
  assert.equal(hasNonV1VersionPathSegment(''), false);
  assert.equal(hasNonV1VersionPathSegment(undefined), false);
});

test('isRawFullUrlProvider detects ## suffixes and full-url meta flags', () => {
  assert.equal(isRawFullUrlProvider('https://api.example.com/v1/chat/completions##'), true);
  assert.equal(isRawFullUrlProvider(' https://api.example.com/v1## '), true);
  assert.equal(isRawFullUrlProvider('https://api.example.com/v1', { isFullUrl: true }), true);
  assert.equal(isRawFullUrlProvider('https://api.example.com/v1', { is_full_url: true }), true);
  assert.equal(isRawFullUrlProvider('https://api.example.com/v1', { isFullUrl: false }), false);
  assert.equal(isRawFullUrlProvider('https://api.example.com/v1', undefined), false);
});

test('single_active still requires the gateway for channel-specific adaptations', () => {
  // GitHub Copilot: token exchange and header injection live in the gateway.
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({
        apiFormat: 'openai_chat',
        baseUrl: 'https://api.githubcopilot.com',
        meta: {
          gatewayProfile: {
            tool: 'codex',
            profileId: 'github_copilot',
            endpointId: 'openai_chat',
          },
        },
      }),
      'single_active',
      'chat',
    ),
    true,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({
        apiFormat: 'openai_chat',
        baseUrl: 'https://api.githubcopilot.com',
        meta: { providerType: 'github_copilot' },
      }),
      'single_active',
      'chat',
    ),
    true,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({
        apiFormat: 'anthropic',
        baseUrl: 'https://api.githubcopilot.com',
        meta: { gatewayProfile: { profileId: 'github_copilot' } },
      }),
      'single_active',
      'anthropic',
    ),
    true,
  );

  // Non-/v1 version path on a chat agent: the direct projection only strips /v1.
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({
        apiFormat: 'openai_chat',
        baseUrl: 'https://open.bigmodel.cn/api/coding/paas/v4',
      }),
      'single_active',
      'chat',
    ),
    true,
  );

  // Raw full URLs cannot be direct-projected.
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({
        apiFormat: 'openai_chat',
        baseUrl: 'https://api.example.com/v1/chat/completions##',
      }),
      'single_active',
      'chat',
    ),
    true,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({
        apiFormat: 'openai_chat',
        baseUrl: 'https://api.example.com/v1',
        meta: { isFullUrl: true },
      }),
      'single_active',
      'chat',
    ),
    true,
  );
});

test('single_active direct mode accepts /v1 and non-version path tails', () => {
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({ apiFormat: 'openai_chat', baseUrl: 'https://api.example.com/v1' }),
      'single_active',
      'chat',
    ),
    false,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({ apiFormat: 'openai_chat', baseUrl: 'https://api.example.com/v2ray' }),
      'single_active',
      'chat',
    ),
    false,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({ apiFormat: 'openai_chat', baseUrl: 'https://v2ray.example.com/v1' }),
      'single_active',
      'chat',
    ),
    false,
  );
  // The non-/v1 version rule only applies to chat-native agents.
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({ apiFormat: 'anthropic', baseUrl: 'https://api.example.com/v4' }),
      'single_active',
      'anthropic',
    ),
    false,
  );
  assert.equal(
    agentProviderNeedsGatewayProxy(
      buildProvider({
        apiFormat: 'anthropic',
        baseUrl: 'https://api.example.com/anthropic',
        meta: { gatewayProfile: { profileId: 'deepseek' } },
      }),
      'single_active',
      'anthropic',
    ),
    false,
  );
});
