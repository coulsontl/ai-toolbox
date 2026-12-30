/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { ModelRouterStickySessionView } from '../../../../../services/pluginsApi.ts';
import {
  filterStickySessions,
  formatStickyCountdown,
  formatStickyLastUsedTime,
  resolveStickyDisplayTitle,
  truncateSessionKey,
} from '../../../../../features/coding/plugins/utils/stickySessionHelpers.ts';

function sessionFixture(
  patch: Partial<ModelRouterStickySessionView> = {},
): ModelRouterStickySessionView {
  return {
    sessionKey: 'sess-abcdef1234567890',
    sessionSource: 'prompt_cache_key',
    modelId: 'claude-sonnet-4-6',
    modelDisplayName: 'Claude Sonnet 4.6',
    routeId: 'route-1',
    effectiveStickyMode: 'prefer_previous_channel',
    targetId: 'target-1',
    providerId: 'custom-aaa',
    providerName: 'Alpha Channel',
    targetModel: 'claude-sonnet-4-6',
    accountKey: null,
    accountDisplayName: null,
    apiKeyId: null,
    apiKeyName: null,
    hitCount: 3,
    lastUsedAt: 1_700_000_000_000,
    remainingSecs: 1785,
    rebindCandidates: [],
    ...patch,
  };
}

test('formatStickyCountdown renders total minutes and seconds', () => {
  assert.equal(formatStickyCountdown(0), '00:00');
  assert.equal(formatStickyCountdown(-5), '00:00');
  assert.equal(formatStickyCountdown(Number.NaN), '00:00');
  assert.equal(formatStickyCountdown(Number.POSITIVE_INFINITY), '00:00');
  assert.equal(formatStickyCountdown(5), '00:05');
  assert.equal(formatStickyCountdown(59.9), '00:59');
  assert.equal(formatStickyCountdown(60), '01:00');
  assert.equal(formatStickyCountdown(1785), '29:45');
  assert.equal(formatStickyCountdown(3600), '60:00');
  assert.equal(formatStickyCountdown(332 * 60 + 52), '332:52');
});

test('truncateSessionKey keeps short keys and shortens long ones', () => {
  assert.equal(truncateSessionKey(''), '');
  assert.equal(truncateSessionKey('abc'), 'abc');
  assert.equal(truncateSessionKey('123456789012'), '123456789012');
  assert.equal(truncateSessionKey('1234567890123'), '123456789012...');
  assert.equal(truncateSessionKey('abcdefghijklmnop', 4), 'abcd...');
  assert.equal(truncateSessionKey('abcdefgh', 0), 'a...');
  assert.equal(truncateSessionKey('abcdefgh', Number.NaN), 'abcdefgh');
});

test('formatStickyLastUsedTime formats local timestamps as YYYY/MM/DD HH:mm:ss', () => {
  const local = new Date(2026, 11, 30, 9, 5, 7).getTime();
  assert.equal(formatStickyLastUsedTime(local), '2026/12/30 09:05:07');
  const midnight = new Date(2025, 0, 2, 0, 0, 0).getTime();
  assert.equal(formatStickyLastUsedTime(midnight), '2025/01/02 00:00:00');
  assert.equal(formatStickyLastUsedTime(0), '—');
  assert.equal(formatStickyLastUsedTime(-1), '—');
  assert.equal(formatStickyLastUsedTime(Number.NaN), '—');
});

test('filterStickySessions matches model, channel, account, key and source case-insensitively', () => {
  const sessions = [
    sessionFixture({
      sessionKey: 'key-alpha',
      sessionSource: 'prompt_cache_key',
      modelId: 'gpt-5',
      modelDisplayName: 'GPT 5',
      providerId: 'custom-openai',
      providerName: 'OpenAI Main',
      targetModel: 'gpt-5-2025',
      accountKey: 'acct-1',
      accountDisplayName: 'Work Account',
      apiKeyId: 'ak-1',
      apiKeyName: 'Prod Key',
    }),
    sessionFixture({
      sessionKey: 'key-beta',
      sessionSource: 'session_header',
      modelId: 'claude-opus-4',
      modelDisplayName: 'Claude Opus 4',
      providerId: 'custom-anth',
      providerName: 'Anthropic Main',
      targetModel: 'claude-opus-4-6',
      accountKey: 'acct-2',
      accountDisplayName: null,
      apiKeyId: null,
      apiKeyName: null,
    }),
  ];
  const keys = (query: string) => filterStickySessions(sessions, query).map((s) => s.sessionKey);

  assert.deepEqual(keys(''), ['key-alpha', 'key-beta']);
  assert.deepEqual(keys('   '), ['key-alpha', 'key-beta']);
  assert.deepEqual(keys('GPT-5'), ['key-alpha']);
  assert.deepEqual(keys('anthropic'), ['key-beta']);
  assert.deepEqual(keys('work account'), ['key-alpha']);
  assert.deepEqual(keys('acct-2'), ['key-beta']);
  assert.deepEqual(keys('prod key'), ['key-alpha']);
  assert.deepEqual(keys('prompt_cache'), ['key-alpha']);
  assert.deepEqual(keys('key-beta'), ['key-beta']);
  assert.deepEqual(keys('no-such-binding'), []);
});

test('resolveStickyDisplayTitle prefers the account name then channel and model', () => {
  assert.deepEqual(
    resolveStickyDisplayTitle(sessionFixture({
      accountDisplayName: 'Work Account',
      accountKey: 'acct-1',
      providerName: 'OpenAI Main',
      targetModel: 'gpt-5',
    })),
    { primary: 'Work Account', secondary: 'OpenAI Main · gpt-5' },
  );
  assert.deepEqual(
    resolveStickyDisplayTitle(sessionFixture({
      accountDisplayName: '   ',
      accountKey: 'acct-2',
      providerName: 'Anthropic Main',
      targetModel: 'claude-opus-4',
    })),
    { primary: 'acct-2', secondary: 'Anthropic Main · claude-opus-4' },
  );
  assert.deepEqual(
    resolveStickyDisplayTitle(sessionFixture({
      accountDisplayName: null,
      accountKey: null,
      providerName: 'OpenAI Main',
      targetModel: 'gpt-5',
    })),
    { primary: 'OpenAI Main · gpt-5', secondary: null },
  );
  assert.deepEqual(
    resolveStickyDisplayTitle(sessionFixture({
      accountDisplayName: null,
      accountKey: null,
      providerName: '  ',
      providerId: 'custom-fallback',
      targetModel: 'gpt-5',
    })),
    { primary: 'custom-fallback · gpt-5', secondary: null },
  );
});
