/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

import type {
  PluginApiKeyView,
  PluginCliTarget,
} from '../../../../../services/pluginsApi.ts';
import {
  filterAvailableApiKeysForProvider,
  isApiKeyEligibleForProvider,
  resolveAddToCliApiKeyId,
  shouldShowApiKeySelector,
} from '../../../../../features/coding/plugins/utils/addPluginToCliHelpers.ts';

function makeKey(overrides: Partial<PluginApiKeyView> & { id: string }): PluginApiKeyView {
  return {
    name: '默认密钥',
    remark: '',
    keyPrefix: 'sk-atb-',
    keyLast4: 'abcd',
    keyPreview: 'sk-atb-••••••••abcd',
    enabled: true,
    channelScope: 'all',
    allowedChannelIds: [],
    toolScope: 'all',
    allowedToolNames: [],
    allowedModels: [],
    allowedIps: [],
    createdAt: '2026-01-01T00:00:00Z',
    updatedAt: '2026-01-01T00:00:00Z',
    usage: {
      requestCount: 0,
      successCount: 0,
      inputTokens: 0,
      outputTokens: 0,
      cacheReadTokens: 0,
      cacheCreationTokens: 0,
      totalTokens: 0,
      totalCostUsd: '0',
      lastUsedAt: null,
    },
    ...overrides,
  };
}

function makeTarget(
  cliKey: string,
  mode: PluginCliTarget['mode'],
): PluginCliTarget {
  return {
    cliKey,
    label: cliKey,
    mode,
    supported: true,
  };
}

const CODEX_TARGET = makeTarget('codex', 'gateway_takeover');
const CLAUDE_CODE_TARGET = makeTarget('claudecode', 'direct_plugin_route');
const AGENT_TARGET = makeTarget('agent:antigravity', 'agent_cli');

test('API key selector shows for every CLI target mode when auth is enabled', () => {
  for (const target of [CODEX_TARGET, CLAUDE_CODE_TARGET, AGENT_TARGET]) {
    assert.equal(
      shouldShowApiKeySelector([target], true),
      true,
      `${target.mode} target should show the API key selector`,
    );
  }
  assert.equal(shouldShowApiKeySelector([], true), false);
  assert.equal(shouldShowApiKeySelector([CODEX_TARGET], false), false);
  assert.equal(shouldShowApiKeySelector([CODEX_TARGET, AGENT_TARGET], true), true);
});

test('selected apiKeyId is passed through for gateway, direct and agent CLIs', () => {
  for (const target of [CODEX_TARGET, CLAUDE_CODE_TARGET, AGENT_TARGET]) {
    assert.equal(shouldShowApiKeySelector([target], true), true);
    assert.equal(
      resolveAddToCliApiKeyId(true, 'key-1'),
      'key-1',
      `${target.mode} target should receive the selected apiKeyId`,
    );
  }
});

test('placeholder selection sends apiKeyId: null and disabled auth hides the selector', () => {
  assert.equal(resolveAddToCliApiKeyId(true, ''), null);
  assert.equal(resolveAddToCliApiKeyId(false, 'key-1'), null);
  assert.equal(resolveAddToCliApiKeyId(false, ''), null);
  assert.equal(shouldShowApiKeySelector([CODEX_TARGET, CLAUDE_CODE_TARGET], false), false);
});

test('channelScope none keys are excluded even for the model router', () => {
  const noneKey = makeKey({ id: 'none', channelScope: 'none', allowedChannelIds: [] });
  const noneSelectedKey = makeKey({
    id: 'none-selected',
    channelScope: 'none',
    allowedChannelIds: ['model-router', 'zai'],
  });

  assert.equal(isApiKeyEligibleForProvider(noneKey, 'zai'), false);
  assert.equal(isApiKeyEligibleForProvider(noneKey, 'model-router'), false);
  assert.equal(isApiKeyEligibleForProvider(noneSelectedKey, 'model-router'), false);

  assert.deepEqual(
    filterAvailableApiKeysForProvider([noneKey, noneSelectedKey], 'model-router', true),
    [],
  );
});

test('only enabled keys within the channel scope are offered', () => {
  const allKey = makeKey({ id: 'all', channelScope: 'all' });
  const selectedMatch = makeKey({
    id: 'selected-match',
    channelScope: 'selected',
    allowedChannelIds: ['zai'],
  });
  const selectedOther = makeKey({
    id: 'selected-other',
    channelScope: 'selected',
    allowedChannelIds: ['openrouter'],
  });
  const selectedEmpty = makeKey({
    id: 'selected-empty',
    channelScope: 'selected',
    allowedChannelIds: [],
  });
  const disabledKey = makeKey({ id: 'disabled', enabled: false, channelScope: 'all' });
  const legacyEmpty = makeKey({
    id: 'legacy-empty',
    channelScope: undefined as unknown as PluginApiKeyView['channelScope'],
    allowedChannelIds: [],
  });
  const legacyScoped = makeKey({
    id: 'legacy-scoped',
    channelScope: undefined as unknown as PluginApiKeyView['channelScope'],
    allowedChannelIds: ['zai'],
  });

  const keys = [
    allKey,
    selectedMatch,
    selectedOther,
    selectedEmpty,
    disabledKey,
    legacyEmpty,
    legacyScoped,
  ];

  assert.deepEqual(
    filterAvailableApiKeysForProvider(keys, 'zai', true).map((key) => key.id),
    ['all', 'selected-match', 'legacy-empty', 'legacy-scoped'],
  );
  assert.deepEqual(
    filterAvailableApiKeysForProvider(keys, 'openrouter', true).map((key) => key.id),
    ['all', 'selected-other', 'legacy-empty'],
  );
  // Model router accepts any enabled key that still has channel access.
  assert.deepEqual(
    filterAvailableApiKeysForProvider(keys, 'model-router', true).map((key) => key.id),
    ['all', 'selected-match', 'selected-other', 'selected-empty', 'legacy-empty', 'legacy-scoped'],
  );
  assert.deepEqual(filterAvailableApiKeysForProvider(keys, 'zai', false), []);
});

test('AddPluginToCliModal wires the shared helpers for every CLI type', () => {
  const modalSource = readFileSync(
    new URL(
      '../../../../../features/coding/plugins/components/AddPluginToCliModal.tsx',
      import.meta.url,
    ),
    'utf8',
  );

  assert.match(modalSource, /filterAvailableApiKeysForProvider\(apiKeys, provider\.id, authEnabled\)/);
  assert.match(
    modalSource,
    /const showApiKeySelector = shouldShowApiKeySelector\(selectedTargets, authEnabled\);/,
  );
  assert.match(
    modalSource,
    /apiKeyId: resolveAddToCliApiKeyId\(authEnabled, apiKeyId\),/,
  );
  // The old direct-route-only gates must not come back.
  assert.equal(modalSource.includes("target.mode === 'direct_plugin_route' && authEnabled"), false);
  assert.equal(modalSource.includes('const showApiKeySelector = hasDirectTarget && authEnabled;'), false);
  // The placeholder option stays selectable.
  assert.match(modalSource, /value: '',\s*label: t\('plugins\.addToCli\.apiKeyPlaceholder'\),/);
});
