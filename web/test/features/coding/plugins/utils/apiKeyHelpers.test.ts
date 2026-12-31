/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type {
  PluginApiKeyAccessScope,
  PluginApiKeyView,
} from '../../../../../services/pluginsApi.ts';
import {
  API_KEY_TABLE_COLUMN_DEFS,
  API_KEY_TABLE_COLUMN_SPECS,
  BUILTIN_SEARCH_MCP_TOOLS,
  applyApiKeyPermissionPreset,
  buildApiKeyTableGridLayout,
  detectApiKeyPermissionPreset,
  deriveLanModelRouterEndpoints,
  derivePluginToolsMcpEndpoint,
  filterApiKeys,
  formatAllowedIpsInput,
  formatCompactTokenCount,
  formatSuccessRate,
  formatUsagePercent,
  formatUsdCost,
  generateRandomApiKeySecret,
  parseAllowedIpsInput,
  resolveApiKeyChannelLabels,
  resolveApiKeyLastUsedText,
  resolveApiKeyToolLabels,
  resolveEffectiveChannelScope,
  resolveEffectiveToolScope,
  validateCustomApiKeyInput,
  type ApiKeyToolOption,
} from '../../../../../features/coding/plugins/utils/apiKeyHelpers.ts';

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

const TOOL_KEYS = [
  makeKey({
    id: 'key-tools',
    name: '搜索工具',
    channelScope: 'none',
    toolScope: 'selected',
    allowedToolNames: ['web_search', 'weather-tools_forecast'],
  }),
  makeKey({
    id: 'key-all-tools',
    name: '全能密钥',
    channelScope: 'all',
    toolScope: 'all',
  }),
];

const TOOL_OPTIONS = new Map<string, ApiKeyToolOption>([
  [
    'web_search',
    {
      mcpName: 'web_search',
      label: '网页搜索',
      description: 'Search the web through enabled sources',
      source: 'builtin-search',
      available: true,
    },
  ],
  [
    'weather-tools_forecast',
    {
      mcpName: 'weather-tools_forecast',
      label: 'weather-tools_forecast',
      description: 'Forecast city weather',
      source: 'plugin',
      pluginName: 'Weather Kit',
      available: true,
    },
  ],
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

test('filterApiKeys searches allowed MCP tool names, labels, descriptions and plugin names', () => {
  assert.deepEqual(
    filterApiKeys(TOOL_KEYS, 'web_search', 'all').map((item) => item.id),
    ['key-tools'],
  );
  assert.deepEqual(
    filterApiKeys(TOOL_KEYS, 'weather-tools_forecast', 'all').map((item) => item.id),
    ['key-tools'],
  );
  // Tool labels, descriptions and plugin names require the tool option map.
  assert.deepEqual(
    filterApiKeys(TOOL_KEYS, '网页搜索', 'all', undefined, TOOL_OPTIONS).map((item) => item.id),
    ['key-tools'],
  );
  assert.deepEqual(
    filterApiKeys(TOOL_KEYS, 'forecast city', 'all', undefined, TOOL_OPTIONS).map((item) => item.id),
    ['key-tools'],
  );
  assert.deepEqual(
    filterApiKeys(TOOL_KEYS, 'weather kit', 'all', undefined, TOOL_OPTIONS).map((item) => item.id),
    ['key-tools'],
  );
  assert.deepEqual(
    filterApiKeys(TOOL_KEYS, 'forecast city', 'all'),
    [],
  );
  // A key with no selected tools still matches its own name only.
  assert.deepEqual(
    filterApiKeys(TOOL_KEYS, '全能', 'all').map((item) => item.id),
    ['key-all-tools'],
  );
});

test('resolveEffectiveChannelScope prefers explicit scope and falls back for legacy rows', () => {
  assert.equal(
    resolveEffectiveChannelScope({ channelScope: 'none', allowedChannelIds: ['ch-a'] }),
    'none',
  );
  assert.equal(
    resolveEffectiveChannelScope({ channelScope: 'selected', allowedChannelIds: [] }),
    'selected',
  );
  assert.equal(resolveEffectiveChannelScope({ allowedChannelIds: [] }), 'all');
  assert.equal(resolveEffectiveChannelScope({ allowedChannelIds: ['ch-a'] }), 'selected');
  assert.equal(
    resolveEffectiveChannelScope({
      channelScope: 'bogus' as PluginApiKeyAccessScope,
      allowedChannelIds: [],
    }),
    'all',
  );
});

test('resolveEffectiveToolScope prefers explicit scope and falls back for legacy rows', () => {
  assert.equal(
    resolveEffectiveToolScope({ toolScope: 'selected', allowedToolNames: ['web_search'] }),
    'selected',
  );
  assert.equal(
    resolveEffectiveToolScope({ toolScope: 'none', allowedToolNames: ['web_search'] }),
    'none',
  );
  assert.equal(
    resolveEffectiveToolScope({ allowedToolNames: ['web_search'], allowedChannelIds: [] }),
    'selected',
  );
  assert.equal(resolveEffectiveToolScope({ allowedChannelIds: [] }), 'all');
  assert.equal(resolveEffectiveToolScope({ channelScope: 'all' }), 'all');
  assert.equal(
    resolveEffectiveToolScope({ channelScope: 'selected', allowedChannelIds: ['ch-a'] }),
    'none',
  );
  assert.equal(resolveEffectiveToolScope({ channelScope: 'none' }), 'none');
  assert.equal(resolveEffectiveToolScope({ allowedChannelIds: ['ch-a'] }), 'none');
});

test('detectApiKeyPermissionPreset matches exact preset states only', () => {
  assert.deepEqual(BUILTIN_SEARCH_MCP_TOOLS, ['web_search', 'web_fetch']);
  assert.equal(detectApiKeyPermissionPreset('all', [], 'all', []), 'full');
  assert.equal(detectApiKeyPermissionPreset('all', [], 'none', []), 'channels_only');
  assert.equal(detectApiKeyPermissionPreset('none', [], 'all', []), 'tools_only');
  assert.equal(
    detectApiKeyPermissionPreset('none', [], 'selected', ['web_search', 'web_fetch']),
    'search_only',
  );
  assert.equal(
    detectApiKeyPermissionPreset('none', [], 'selected', ['web_fetch', 'web_search']),
    'search_only',
  );
  // Duplicates, extra tools or an empty selection are not the built-in pair.
  assert.equal(
    detectApiKeyPermissionPreset('none', [], 'selected', ['web_search', 'web_search']),
    'custom',
  );
  assert.equal(
    detectApiKeyPermissionPreset('none', [], 'selected', ['web_search', 'web_fetch', 'custom_tool']),
    'custom',
  );
  assert.equal(detectApiKeyPermissionPreset('none', [], 'selected', []), 'custom');
  // Stray allowlist entries break an exact preset match.
  assert.equal(detectApiKeyPermissionPreset('all', ['ch-alpha'], 'all', []), 'custom');
  assert.equal(detectApiKeyPermissionPreset('all', [], 'none', ['web_search']), 'custom');
  assert.equal(
    detectApiKeyPermissionPreset('none', ['ch-alpha'], 'selected', ['web_search', 'web_fetch']),
    'custom',
  );
  // Restricted selections that match no preset stay custom.
  assert.equal(detectApiKeyPermissionPreset('selected', ['ch-alpha'], 'none', []), 'custom');
  assert.equal(
    detectApiKeyPermissionPreset('selected', ['ch-alpha'], 'selected', ['web_search']),
    'custom',
  );
});

test('applyApiKeyPermissionPreset expands each preset and round-trips detection', () => {
  assert.deepEqual(applyApiKeyPermissionPreset('search_only'), {
    channelScope: 'none',
    allowedChannelIds: [],
    toolScope: 'selected',
    allowedToolNames: ['web_search', 'web_fetch'],
  });
  assert.deepEqual(applyApiKeyPermissionPreset('full'), {
    channelScope: 'all',
    allowedChannelIds: [],
    toolScope: 'all',
    allowedToolNames: [],
  });
  assert.deepEqual(applyApiKeyPermissionPreset('channels_only'), {
    channelScope: 'all',
    allowedChannelIds: [],
    toolScope: 'none',
    allowedToolNames: [],
  });
  assert.deepEqual(applyApiKeyPermissionPreset('tools_only'), {
    channelScope: 'none',
    allowedChannelIds: [],
    toolScope: 'all',
    allowedToolNames: [],
  });
  for (const preset of ['search_only', 'full', 'channels_only', 'tools_only'] as const) {
    const state = applyApiKeyPermissionPreset(preset);
    assert.equal(
      detectApiKeyPermissionPreset(
        state.channelScope,
        state.allowedChannelIds,
        state.toolScope,
        state.allowedToolNames,
      ),
      preset,
    );
  }
});

test('resolveApiKeyToolLabels resolves known tools and flags removed or unavailable ones', () => {
  const optionByName = new Map<string, ApiKeyToolOption>([
    [
      'web_search',
      {
        mcpName: 'web_search',
        label: '网页搜索',
        description: '',
        source: 'builtin-search',
        available: true,
      },
    ],
    [
      'gray-tool',
      {
        mcpName: 'gray-tool',
        label: 'gray-tool',
        description: '',
        source: 'plugin',
        pluginName: 'Gray',
        available: false,
      },
    ],
  ]);
  assert.deepEqual(resolveApiKeyToolLabels([], optionByName), []);
  assert.deepEqual(
    resolveApiKeyToolLabels(
      ['web_search', ' web_search ', '', 'gray-tool', 'removed_tool'],
      optionByName,
    ),
    [
      { name: 'web_search', label: '网页搜索', missing: false },
      { name: 'gray-tool', label: 'gray-tool', missing: true },
      { name: 'removed_tool', label: 'removed_tool', missing: true },
    ],
  );
});

test('derivePluginToolsMcpEndpoint derives the /mcp/plugins endpoint from settings, port or publicUrl', () => {
  assert.equal(
    derivePluginToolsMcpEndpoint('http://127.0.0.1:8765/plugin/model-router/v1', '', 8765),
    'http://127.0.0.1:8765/mcp/plugins',
  );
  // Wildcard binds dial loopback, matching the backend endpoint builder.
  assert.equal(
    derivePluginToolsMcpEndpoint('http://0.0.0.0:8787/plugin/model-router/v1', '', 0),
    'http://127.0.0.1:8787/mcp/plugins',
  );
  assert.equal(
    derivePluginToolsMcpEndpoint('http://[::]:8787/plugin/model-router/v1', null, 0),
    'http://127.0.0.1:8787/mcp/plugins',
  );
  assert.equal(derivePluginToolsMcpEndpoint('', '', 9000), 'http://127.0.0.1:9000/mcp/plugins');
  // A configured public URL wins and keeps any sub-path prefix.
  assert.equal(
    derivePluginToolsMcpEndpoint('http://127.0.0.1:8765/plugin/model-router/v1', 'https://box.example.com/', 8765),
    'https://box.example.com/mcp/plugins',
  );
  assert.equal(
    derivePluginToolsMcpEndpoint('', 'https://box.example.com/ai-toolbox/', 0),
    'https://box.example.com/ai-toolbox/mcp/plugins',
  );
  assert.equal(derivePluginToolsMcpEndpoint('', '', 0), null);
  assert.equal(derivePluginToolsMcpEndpoint('not a url', '', 0), null);
  assert.equal(derivePluginToolsMcpEndpoint(null, null, Number.NaN), null);
  // Root compatibility mode serves MCP at `/mcp` instead of `/mcp/plugins`.
  assert.equal(
    derivePluginToolsMcpEndpoint(
      'http://127.0.0.1:8765/plugin/model-router/v1',
      '',
      8765,
      true,
    ),
    'http://127.0.0.1:8765/mcp',
  );
  assert.equal(
    derivePluginToolsMcpEndpoint(
      'http://0.0.0.0:8787/plugin/model-router/v1',
      null,
      0,
      true,
    ),
    'http://127.0.0.1:8787/mcp',
  );
  assert.equal(
    derivePluginToolsMcpEndpoint('', 'https://box.example.com/ai-toolbox/', 0, true),
    'https://box.example.com/ai-toolbox/mcp',
  );
  assert.equal(
    derivePluginToolsMcpEndpoint('', '', 9000, true),
    'http://127.0.0.1:9000/mcp',
  );
  assert.equal(
    derivePluginToolsMcpEndpoint(
      'http://127.0.0.1:8765/plugin/model-router/v1',
      '',
      8765,
      false,
    ),
    'http://127.0.0.1:8765/mcp/plugins',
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
  // Root compatibility mode drops the `/plugin/model-router` prefix.
  assert.deepEqual(
    deriveLanModelRouterEndpoints(
      [' 192.168.31.3 ', '192.168.31.3', '10.0.0.8'],
      8765,
      true,
    ),
    [
      {
        address: '192.168.31.3',
        openai: 'http://192.168.31.3:8765/v1',
        anthropic: 'http://192.168.31.3:8765',
        gemini: 'http://192.168.31.3:8765/v1beta',
      },
      {
        address: '10.0.0.8',
        openai: 'http://10.0.0.8:8765/v1',
        anthropic: 'http://10.0.0.8:8765',
        gemini: 'http://10.0.0.8:8765/v1beta',
      },
    ],
  );
  assert.deepEqual(deriveLanModelRouterEndpoints(['192.168.31.3'], 0, true), []);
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

test('generateRandomApiKeySecret matches the backend sk-atb-<48 alnum> format', () => {
  const first = generateRandomApiKeySecret();
  const second = generateRandomApiKeySecret();
  assert.equal(first.length, 'sk-atb-'.length + 48);
  assert.ok(first.startsWith('sk-atb-'));
  assert.match(first.slice('sk-atb-'.length), /^[A-Za-z0-9]{48}$/);
  assert.match(second.slice('sk-atb-'.length), /^[A-Za-z0-9]{48}$/);
  assert.notEqual(first, second);
});

test('validateCustomApiKeyInput mirrors the backend length and charset rules', () => {
  assert.equal(validateCustomApiKeyInput(''), 'empty');
  assert.equal(validateCustomApiKeyInput('   \n\t '), 'empty');
  assert.equal(validateCustomApiKeyInput('short'), 'too_short');
  assert.equal(validateCustomApiKeyInput('1234567'), 'too_short');
  assert.equal(validateCustomApiKeyInput('a'.repeat(257)), 'too_long');
  assert.equal(validateCustomApiKeyInput('has space'), 'invalid_chars');
  assert.equal(validateCustomApiKeyInput('line\nbreak'), 'invalid_chars');
  assert.equal(validateCustomApiKeyInput('tab\tchar1'), 'invalid_chars');
  assert.equal(validateCustomApiKeyInput('密钥密钥密钥密钥'), 'invalid_chars');
  assert.equal(validateCustomApiKeyInput('valid-key_123!'), null);
  assert.equal(validateCustomApiKeyInput('  my-key_123  '), null);
  assert.equal(validateCustomApiKeyInput('a'.repeat(8)), null);
  assert.equal(validateCustomApiKeyInput('a'.repeat(256)), null);
});

test('API key table column defs decouple default minimum widths from shrink limits', () => {
  const defs = new Map(
    API_KEY_TABLE_COLUMN_DEFS.map((column) => [column.key, column]),
  );
  const expected = [
    ['name', 118, 72],
    ['key', 180, 96],
    ['scope', 140, 84],
    ['usage', 100, 64],
    ['status', 100, 56],
    ['lastUsed', 92, 60],
    ['actions', 96, 72],
  ] as const;
  for (const [key, defaultMinWidth, minWidth] of expected) {
    assert.equal(defs.get(key)?.defaultMinWidth, defaultMinWidth, `${key} defaultMinWidth`);
    assert.equal(defs.get(key)?.minWidth, minWidth, `${key} minWidth`);
  }
});

test('API key table column width specs use the shrink lower bounds', () => {
  assert.deepEqual(API_KEY_TABLE_COLUMN_SPECS.name, { minWidth: 72 });
  assert.deepEqual(API_KEY_TABLE_COLUMN_SPECS.key, { minWidth: 96 });
  assert.deepEqual(API_KEY_TABLE_COLUMN_SPECS.scope, { minWidth: 84 });
  assert.deepEqual(API_KEY_TABLE_COLUMN_SPECS.usage, { minWidth: 64 });
  assert.deepEqual(API_KEY_TABLE_COLUMN_SPECS.status, { minWidth: 56 });
  assert.deepEqual(API_KEY_TABLE_COLUMN_SPECS.lastUsed, { minWidth: 60 });
  assert.deepEqual(API_KEY_TABLE_COLUMN_SPECS.actions, { minWidth: 72 });
});

test('buildApiKeyTableGridLayout keeps the default baseline before customization', () => {
  assert.deepEqual(buildApiKeyTableGridLayout(), {
    gridTemplateColumns:
      'minmax(118px, 1.2fr) minmax(180px, 1.5fr) minmax(140px, 1.25fr) '
      + 'minmax(100px, 1fr) 100px minmax(92px, 0.8fr) 96px',
    minWidth: 898,
  });
});

test('buildApiKeyTableGridLayout shrinks every column to its lower bound', () => {
  assert.deepEqual(
    buildApiKeyTableGridLayout({
      name: 72,
      key: 96,
      scope: 84,
      usage: 64,
      status: 56,
      lastUsed: 60,
      actions: 72,
    }),
    {
      gridTemplateColumns: '72px 96px 84px 64px 56px 60px 72px',
      minWidth: 576,
    },
  );
  assert.deepEqual(buildApiKeyTableGridLayout({ actions: 72 }), {
    gridTemplateColumns:
      'minmax(118px, 1.2fr) minmax(180px, 1.5fr) minmax(140px, 1.25fr) '
      + 'minmax(100px, 1fr) 100px minmax(92px, 0.8fr) 72px',
    minWidth: 874,
  });
});

test('buildApiKeyTableGridLayout clamps custom widths to the shrink bounds', () => {
  assert.deepEqual(buildApiKeyTableGridLayout({ key: 10, actions: 10 }), {
    gridTemplateColumns:
      'minmax(118px, 1.2fr) 96px minmax(140px, 1.25fr) minmax(100px, 1fr) '
      + '100px minmax(92px, 0.8fr) 72px',
    minWidth: 790,
  });
  assert.deepEqual(
    buildApiKeyTableGridLayout({ name: 200, key: 10, status: 150, actions: 5000 }),
    {
      gridTemplateColumns:
        '200px 96px minmax(140px, 1.25fr) minmax(100px, 1fr) 150px '
        + 'minmax(92px, 0.8fr) 1200px',
      minWidth: 2050,
    },
  );
});
