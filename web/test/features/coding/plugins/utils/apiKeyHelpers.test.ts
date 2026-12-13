/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { PluginApiKeyView } from '../../../../../services/pluginsApi.ts';
import {
  deriveLanModelRouterEndpoints,
  filterApiKeys,
  formatAllowedIpsInput,
  formatCompactTokenCount,
  formatSuccessRate,
  formatUsagePercent,
  formatUsdCost,
  parseAllowedIpsInput,
  resolveApiKeyChannelLabels,
  resolveApiKeyLastUsedText,
} from '../../../../../features/coding/plugins/utils/apiKeyHelpers.ts';

function makeKey(overrides: Partial<PluginApiKeyView> & { id: string }): PluginApiKeyView {
  return {
    name: '默认密钥',
    remark: '',
    keyPrefix: 'sk-atb-',
    keyLast4: 'abcd',
    keyPreview: 'sk-atb-••••••••abcd',
    enabled: true,
    allowedChannelIds: [],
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

const KEYS = [
  makeKey({
    id: 'key-1',
    name: '本地开发',
    remark: 'MacBook 调试',
    allowedChannelIds: ['ch-alpha'],
    allowedIps: ['192.168.31.0/24'],
  }),
  makeKey({
    id: 'key-2',
    name: 'Team Share',
    remark: '',
    enabled: false,
    keyPreview: 'sk-atb-••••••••wxyz',
    allowedChannelIds: ['ch-beta'],
  }),
  makeKey({ id: 'key-3', name: '全部渠道', enabled: true, allowedChannelIds: [] }),
];

const CHANNEL_NAMES = new Map([
  ['ch-alpha', 'Alpha 渠道'],
  ['ch-beta', 'Beta 渠道'],
]);

test('filterApiKeys narrows by status and searches names, remarks, previews and channels', () => {
  assert.deepEqual(
    filterApiKeys(KEYS, '', 'all').map((item) => item.id),
    ['key-1', 'key-2', 'key-3'],
  );
  assert.deepEqual(
    filterApiKeys(KEYS, '', 'enabled').map((item) => item.id),
    ['key-1', 'key-3'],
  );
  assert.deepEqual(
    filterApiKeys(KEYS, '', 'disabled').map((item) => item.id),
    ['key-2'],
  );
  assert.deepEqual(
    filterApiKeys(KEYS, 'macbook', 'all').map((item) => item.id),
    ['key-1'],
  );
  assert.deepEqual(
    filterApiKeys(KEYS, 'wxyz', 'all').map((item) => item.id),
    ['key-2'],
  );
  // Channel display names only participate when the map is provided.
  assert.deepEqual(
    filterApiKeys(KEYS, 'beta 渠道', 'all', CHANNEL_NAMES).map((item) => item.id),
    ['key-2'],
  );
  assert.deepEqual(filterApiKeys(KEYS, 'beta 渠道', 'all'), []);
  assert.deepEqual(filterApiKeys(KEYS, '  ', 'all', CHANNEL_NAMES).length, 3);
  // Per-key source IP / CIDR entries join the search haystack.
  assert.deepEqual(
    filterApiKeys(KEYS, '192.168.31.0/24', 'all').map((item) => item.id),
    ['key-1'],
  );
});

test('parseAllowedIpsInput splits on newlines and ASCII/Chinese separators', () => {
  assert.deepEqual(parseAllowedIpsInput(''), []);
  assert.deepEqual(parseAllowedIpsInput('  \n  '), []);
  assert.deepEqual(
    parseAllowedIpsInput('192.168.31.0/24\n10.0.0.0/8, 192.168.31.3；fd00::/8'),
    ['192.168.31.0/24', '10.0.0.0/8', '192.168.31.3', 'fd00::/8'],
  );
  assert.deepEqual(
    parseAllowedIpsInput(' 192.168.31.0/24 ，192.168.31.0/24,192.168.31.0/24 '),
    ['192.168.31.0/24'],
  );
});

test('formatAllowedIpsInput writes one entry per line', () => {
  assert.equal(formatAllowedIpsInput([]), '');
  assert.equal(
    formatAllowedIpsInput(['192.168.31.0/24', '10.0.0.0/8']),
    '192.168.31.0/24\n10.0.0.0/8',
  );
});

test('deriveLanModelRouterEndpoints builds three protocol URLs per LAN address', () => {
  assert.deepEqual(deriveLanModelRouterEndpoints([], 8765), []);
  assert.deepEqual(deriveLanModelRouterEndpoints(['192.168.31.3'], 0), []);
  assert.deepEqual(deriveLanModelRouterEndpoints(['192.168.31.3'], Number.NaN), []);
  assert.deepEqual(
    deriveLanModelRouterEndpoints(
      [' 192.168.31.3 ', '192.168.31.3', '', '10.0.0.8'],
      8765,
    ),
    [
      {
        address: '192.168.31.3',
        openai: 'http://192.168.31.3:8765/plugin/model-router/v1',
        anthropic: 'http://192.168.31.3:8765/plugin/model-router',
        gemini: 'http://192.168.31.3:8765/plugin/model-router/v1beta',
      },
      {
        address: '10.0.0.8',
        openai: 'http://10.0.0.8:8765/plugin/model-router/v1',
        anthropic: 'http://10.0.0.8:8765/plugin/model-router',
        gemini: 'http://10.0.0.8:8765/plugin/model-router/v1beta',
      },
    ],
  );
});

test('formatCompactTokenCount compacts large counters and keeps small ones exact', () => {
  assert.equal(formatCompactTokenCount(0), '0');
  assert.equal(formatCompactTokenCount(999), '999');
  assert.equal(formatCompactTokenCount(1_500), '1.5K');
  assert.equal(formatCompactTokenCount(12_000), '12K');
  assert.equal(formatCompactTokenCount(1_250_000), '1.3M');
  assert.equal(formatCompactTokenCount(2_000_000_000), '2B');
  assert.equal(formatCompactTokenCount(null), '—');
  assert.equal(formatCompactTokenCount(Number.NaN), '—');
});

test('formatUsdCost keeps small costs visible and handles invalid input', () => {
  assert.equal(formatUsdCost('0'), '$0.00');
  assert.equal(formatUsdCost(0), '$0.00');
  assert.equal(formatUsdCost('1.2345'), '$1.23');
  assert.equal(formatUsdCost('0.0123'), '$0.012');
  assert.equal(formatUsdCost('0.000001'), '$0.000001');
  assert.equal(formatUsdCost('not-a-number'), '$0.00');
  assert.equal(formatUsdCost(undefined), '$0.00');
});

test('formatSuccessRate and formatUsagePercent avoid dividing by zero', () => {
  assert.equal(formatSuccessRate(9, 10), '90.0%');
  assert.equal(formatSuccessRate(1, 3), '33.3%');
  assert.equal(formatSuccessRate(0, 0), '—');
  assert.equal(formatSuccessRate(1, 0), '—');

  assert.equal(formatUsagePercent(25, 100), '25.0%');
  assert.equal(formatUsagePercent(0, 100), '0.0%');
  assert.equal(formatUsagePercent(1, 0), '—');
});

test('resolveApiKeyChannelLabels marks missing channels and drops blank duplicates', () => {
  assert.deepEqual(resolveApiKeyChannelLabels([], CHANNEL_NAMES), []);
  assert.deepEqual(
    resolveApiKeyChannelLabels(['ch-alpha', ' ch-alpha ', '', 'gone-channel'], CHANNEL_NAMES),
    [
      { id: 'ch-alpha', label: 'Alpha 渠道', missing: false },
      { id: 'gone-channel', label: 'gone-channel', missing: true },
    ],
  );
});

test('resolveApiKeyLastUsedText falls back for empty or invalid timestamps', () => {
  assert.equal(resolveApiKeyLastUsedText(null, 'zh-CN', '从未使用'), '从未使用');
  assert.equal(resolveApiKeyLastUsedText('', 'zh-CN', '从未使用'), '从未使用');
  assert.equal(resolveApiKeyLastUsedText('not-a-date', 'zh-CN', '从未使用'), '从未使用');

  const formatted = resolveApiKeyLastUsedText('2026-05-06T07:08:09Z', 'en-US', 'Never');
  assert.notEqual(formatted, 'Never');
  assert.match(formatted, /2026/);
});
