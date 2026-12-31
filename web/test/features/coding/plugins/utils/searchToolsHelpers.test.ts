/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';
import type {
  InstalledPluginRecord,
  PluginSearchConfig,
  PluginSearchMode,
  PluginSearchSourceConfig,
  PluginSearchSourceView,
} from '../../../../../services/pluginsApi.ts';

import {
  BUILTIN_SEARCH_X_CONFIG_PAGE_ID,
  BUILTIN_SEARCH_X_SPEC,
  MCP_TOOLS_TABLE_COLUMN_DEFS,
  MCP_TOOLS_TABLE_COLUMN_SPECS,
  SEARCH_SOURCES_TABLE_COLUMN_DEFS,
  SEARCH_SOURCES_TABLE_COLUMN_SPECS,
  buildMcpToolsTableGridLayout,
  buildSearchRoutingPreview,
  buildSearchSourcesTableGridLayout,
  filterSourceOptions,
  findInstalledPluginForSource,
  getSourceCapabilities,
  hasInstalledSearchX,
  hasSearchableSource,
  isBuiltinSearchXPlugin,
  resolveSourceConfigTarget,
  shouldShowSearchXGuide,
  sourceCanFetch,
  sourceCanSearch,
  sourceIsKeyless,
  sourceNeedsKey,
  sourceReadyWithoutKey,
} from '../../../../../features/coding/plugins/utils/searchToolsHelpers.ts';

const installedPlugin = (
  patch: Partial<InstalledPluginRecord> = {},
): InstalledPluginRecord => ({
  id: 'demo-plugin',
  spec: 'npm:demo-plugin',
  packageName: 'demo-plugin',
  displayName: '',
  version: '1.0.0',
  kind: 'provider',
  enabled: true,
  sourceType: 'npm',
  marketId: null,
  localPath: '/plugins/demo-plugin',
  middlewareEntry: '',
  hasProviderEntry: true,
  providers: [],
  options: null,
  summary: {},
  icon: '',
  installedAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
  ...patch,
});

const searchXRecord = (
  patch: Partial<InstalledPluginRecord> = {},
): InstalledPluginRecord => installedPlugin({
  id: BUILTIN_SEARCH_X_SPEC,
  spec: BUILTIN_SEARCH_X_SPEC,
  packageName: '@ai-toolbox/search-x',
  displayName: 'SearchX',
  sourceType: 'builtin',
  kind: 'provider',
  hasProviderEntry: true,
  localPath: '',
  pages: [
    {
      id: 'config',
      title: 'SearchX',
      titles: { zh: 'SearchX 配置', en: 'SearchX Config' },
      entryFile: 'page.html',
      iconFile: 'icon.svg',
      keepAlive: false,
    },
  ],
  ...patch,
});

const makeSource = (
  patch: Partial<PluginSearchSourceView> = {},
): PluginSearchSourceView => ({
  sourceKey: 'builtin:search-x:github',
  pluginId: BUILTIN_SEARCH_X_SPEC,
  pluginName: 'SearchX',
  searchId: 'github',
  name: 'GitHub',
  description: '',
  reads: true,
  searches: false,
  readPriority: true,
  keyOptional: true,
  needUrl: false,
  keysUrl: '',
  providerId: '',
  enabled: true,
  fallbackOnly: false,
  order: 0,
  timeoutSecs: 15,
  modes: ['fast', 'balanced', 'full'],
  ...patch,
});

test('builtin SearchX detection matches installed id or spec', () => {
  assert.equal(BUILTIN_SEARCH_X_SPEC, 'builtin:search-x');
  assert.equal(BUILTIN_SEARCH_X_CONFIG_PAGE_ID, 'config');
  assert.equal(isBuiltinSearchXPlugin({ id: 'builtin:search-x', spec: 'npm:other' }), true);
  assert.equal(isBuiltinSearchXPlugin({ id: 'local-id', spec: 'builtin:search-x' }), true);
  assert.equal(isBuiltinSearchXPlugin({ id: 'builtin:search-x2', spec: 'npm:other' }), false);

  assert.equal(hasInstalledSearchX([]), false);
  assert.equal(hasInstalledSearchX([installedPlugin()]), false);
  assert.equal(hasInstalledSearchX([searchXRecord()]), true);
  assert.equal(
    hasInstalledSearchX([installedPlugin({ id: 'x', spec: 'builtin:search-x' })]),
    true,
  );
});

test('findInstalledPluginForSource prefers an id match and falls back to spec', () => {
  const specMatch = installedPlugin({ id: 'installed-id', spec: 'source-plugin-id' });
  const idMatch = installedPlugin({ id: 'source-plugin-id', spec: 'npm:other' });

  assert.equal(
    findInstalledPluginForSource('source-plugin-id', [specMatch, idMatch]),
    idMatch,
  );
  assert.equal(findInstalledPluginForSource('source-plugin-id', [specMatch]), specMatch);
  assert.equal(findInstalledPluginForSource('missing', [specMatch, idMatch]), undefined);
});

test('resolveSourceConfigTarget picks the page route, JSON options or unavailable', () => {
  assert.deepEqual(resolveSourceConfigTarget(undefined), { kind: 'unavailable' });

  const searchX = searchXRecord();
  assert.deepEqual(resolveSourceConfigTarget(searchX), {
    kind: 'page',
    pluginId: 'builtin:search-x',
    pageId: 'config',
  });

  assert.deepEqual(
    resolveSourceConfigTarget(installedPlugin({ id: 'demo', pages: [] })),
    { kind: 'options', pluginId: 'demo' },
  );
  assert.deepEqual(
    resolveSourceConfigTarget(installedPlugin({ id: 'demo', pages: undefined })),
    { kind: 'options', pluginId: 'demo' },
  );
});

test('source capability flags distinguish pure readers and priority readers', () => {
  const github = makeSource();
  assert.equal(sourceCanSearch(github), false);
  assert.equal(sourceCanFetch(github), true);
  assert.deepEqual(getSourceCapabilities(github), ['read', 'readPriority']);

  const exa = makeSource({
    sourceKey: 'builtin:search-x:exa',
    searchId: 'exa',
    name: 'Exa',
    reads: true,
    searches: true,
    readPriority: false,
  });
  assert.equal(sourceCanSearch(exa), true);
  assert.equal(sourceCanFetch(exa), true);
  assert.deepEqual(getSourceCapabilities(exa), ['search', 'read']);

  const searchOnly = makeSource({ reads: false, searches: true, readPriority: false });
  assert.deepEqual(getSourceCapabilities(searchOnly), ['search']);

  // Older hosts omit `searches`; missing means searchable.
  const legacy = makeSource({ searches: undefined, reads: false, readPriority: undefined });
  assert.equal(sourceCanSearch(legacy), true);
  assert.deepEqual(getSourceCapabilities(legacy), ['search']);

  const readOnlyNoPriority = makeSource({
    searches: false,
    reads: true,
    readPriority: false,
  });
  assert.deepEqual(getSourceCapabilities(readOnlyNoPriority), ['read']);
});

test('noKey sources are keyless and ready without an API key', () => {
  const keyless = makeSource({ noKey: true, keyOptional: true });
  assert.equal(sourceIsKeyless(keyless), true);
  assert.equal(sourceReadyWithoutKey(keyless), true);
  assert.equal(sourceNeedsKey(keyless), false);

  // Older payloads omit noKey; treat them as keyed unless keyOptional says otherwise.
  const optional = makeSource({ noKey: undefined, keyOptional: true });
  assert.equal(sourceIsKeyless(optional), false);
  assert.equal(sourceReadyWithoutKey(optional), true);
  assert.equal(sourceNeedsKey(optional), false);

  // noKey alone is enough even if a caller forgot to mirror keyOptional.
  const noKeyOnly = makeSource({ noKey: true, keyOptional: false });
  assert.equal(sourceIsKeyless(noKeyOnly), true);
  assert.equal(sourceReadyWithoutKey(noKeyOnly), true);

  const required = makeSource({ noKey: false, keyOptional: false });
  assert.equal(sourceIsKeyless(required), false);
  assert.equal(sourceReadyWithoutKey(required), false);
  assert.equal(sourceNeedsKey(required), true);
});

test('hasSearchableSource and shouldShowSearchXGuide follow searchable sources', () => {
  const githubOnly = [makeSource()];
  const withSearch = [
    makeSource(),
    makeSource({
      sourceKey: 'builtin:search-x:exa',
      searchId: 'exa',
      name: 'Exa',
      searches: true,
      readPriority: false,
    }),
  ];

  assert.equal(hasSearchableSource([]), false);
  assert.equal(hasSearchableSource(githubOnly), false);
  assert.equal(hasSearchableSource(withSearch), true);

  assert.equal(shouldShowSearchXGuide([searchXRecord()], githubOnly), true);
  assert.equal(shouldShowSearchXGuide([searchXRecord()], []), true);
  assert.equal(shouldShowSearchXGuide([searchXRecord()], withSearch), false);
  assert.equal(shouldShowSearchXGuide([installedPlugin()], githubOnly), false);
  assert.equal(shouldShowSearchXGuide([], []), false);
});

test('filterSourceOptions splits searchable and fetchable channels for the drawer', () => {
  const sources = [
    makeSource(),
    makeSource({
      sourceKey: 'builtin:search-x:exa',
      searchId: 'exa',
      name: 'Exa',
      searches: true,
      reads: true,
      readPriority: false,
    }),
    makeSource({
      sourceKey: 'builtin:search-x:search-only',
      searchId: 'search-only',
      name: 'SearchOnly',
      searches: true,
      reads: false,
      readPriority: false,
    }),
  ];

  assert.deepEqual(filterSourceOptions(sources, 'search'), [
    { value: 'builtin:search-x:exa', label: 'Exa (builtin:search-x:exa)' },
    { value: 'builtin:search-x:search-only', label: 'SearchOnly (builtin:search-x:search-only)' },
  ]);
  assert.deepEqual(filterSourceOptions(sources, 'fetch'), [
    { value: 'builtin:search-x:github', label: 'GitHub (builtin:search-x:github)' },
    { value: 'builtin:search-x:exa', label: 'Exa (builtin:search-x:exa)' },
  ]);
  assert.deepEqual(filterSourceOptions([], 'search'), []);
  assert.deepEqual(filterSourceOptions([], 'fetch'), []);
});

const makeRoutingRow = (
  viewPatch: Partial<PluginSearchSourceView> = {},
  configPatch: Partial<PluginSearchSourceConfig> = {},
) => {
  const view = makeSource(viewPatch);
  const config: PluginSearchSourceConfig = {
    sourceKey: view.sourceKey,
    enabled: view.enabled,
    fallbackOnly: view.fallbackOnly,
    order: view.order,
    timeoutSecs: view.timeoutSecs,
    modes: [...view.modes],
    ...configPatch,
  };
  return { key: view.sourceKey, view, config };
};

const makeRoutingDraft = (
  patch: Partial<Pick<PluginSearchConfig, 'defaultMode' | 'fastTimeoutSecs' | 'fetchOrder'>> = {},
) => ({
  defaultMode: 'balanced' as PluginSearchMode,
  fastTimeoutSecs: 5,
  fetchOrder: [] as string[],
  ...patch,
});

const searchRow = (
  searchId: string,
  name: string,
  order: number,
  viewPatch: Partial<PluginSearchSourceView> = {},
  configPatch: Partial<PluginSearchSourceConfig> = {},
) => makeRoutingRow(
  {
    sourceKey: `builtin:search-x:${searchId}`,
    searchId,
    name,
    reads: true,
    searches: true,
    readPriority: false,
    order,
    timeoutSecs: 15,
    modes: ['fast', 'balanced', 'full'],
    ...viewPatch,
  },
  configPatch,
);

test('buildSearchRoutingPreview sorts fast sources serially and caps timeouts', () => {
  const rows = [
    searchRow('exa', 'Exa', 3),
    searchRow('workbuddy', 'WorkBuddy', 0),
    searchRow('tavily', 'Tavily', 2),
    searchRow('keenable', 'Keenable', 1, {}, { timeoutSecs: 2 }),
    searchRow(
      'grok',
      'Grok',
      4,
      { fallbackOnly: true },
      { fallbackOnly: true, timeoutSecs: 20 },
    ),
  ];
  const preview = buildSearchRoutingPreview(
    rows,
    makeRoutingDraft({ defaultMode: 'fast', fastTimeoutSecs: 5 }),
  );
  const fast = preview.searchModes.find((modePreview) => modePreview.mode === 'fast');
  assert.ok(fast);
  assert.equal(fast.strategy, 'serial');
  assert.equal(fast.isDefault, true);
  assert.equal(fast.timeoutCapSecs, 5);
  assert.deepEqual(fast.primary, [
    {
      sourceKey: 'builtin:search-x:workbuddy',
      name: 'WorkBuddy',
      effectiveTimeoutSecs: 5,
    },
    {
      sourceKey: 'builtin:search-x:keenable',
      name: 'Keenable',
      effectiveTimeoutSecs: 2,
    },
    {
      sourceKey: 'builtin:search-x:tavily',
      name: 'Tavily',
      effectiveTimeoutSecs: 5,
    },
    {
      sourceKey: 'builtin:search-x:exa',
      name: 'Exa',
      effectiveTimeoutSecs: 5,
    },
  ]);
  assert.deepEqual(fast.fallback, [
    {
      sourceKey: 'builtin:search-x:grok',
      name: 'Grok',
      effectiveTimeoutSecs: 5,
    },
  ]);
});

test('buildSearchRoutingPreview clamps fast timeout cap and preserves equal-order stability', () => {
  const rows = [
    searchRow('second', 'Second', 1),
    searchRow('first', 'First', 1),
    searchRow('zero', 'Zero', 0, {}, { timeoutSecs: 0 }),
  ];
  const preview = buildSearchRoutingPreview(
    rows,
    makeRoutingDraft({ defaultMode: 'fast', fastTimeoutSecs: 0 }),
  );
  const fast = preview.searchModes.find((modePreview) => modePreview.mode === 'fast');
  assert.ok(fast);
  assert.equal(fast.timeoutCapSecs, 1);
  assert.deepEqual(
    fast.primary.map((source) => [source.name, source.effectiveTimeoutSecs]),
    [
      ['Zero', 1],
      ['Second', 1],
      ['First', 1],
    ],
  );
});

test('buildSearchRoutingPreview marks balanced and full parallel and filters by mode', () => {
  const rows = [
    searchRow('fast-balanced', 'FastBalanced', 0, { modes: ['fast', 'balanced'] }),
    searchRow(
      'balanced-full',
      'BalancedFull',
      1,
      { modes: ['balanced', 'full'] },
      { timeoutSecs: 0 },
    ),
    searchRow('full-only', 'FullOnly', 2, { modes: ['full'] }),
  ];
  const balancedPreview = buildSearchRoutingPreview(
    rows,
    makeRoutingDraft({ defaultMode: 'balanced' }),
  );
  const [fast, balanced, full] = balancedPreview.searchModes;
  assert.equal(fast.strategy, 'serial');
  assert.equal(balanced.strategy, 'parallel');
  assert.equal(full.strategy, 'parallel');
  assert.equal(fast.isDefault, false);
  assert.equal(balanced.isDefault, true);
  assert.equal(full.isDefault, false);
  assert.equal(fast.timeoutCapSecs, 5);
  assert.equal(balanced.timeoutCapSecs, null);
  assert.equal(full.timeoutCapSecs, null);
  assert.deepEqual(fast.primary.map((source) => source.name), ['FastBalanced']);
  assert.deepEqual(balanced.primary.map((source) => source.name), [
    'FastBalanced',
    'BalancedFull',
  ]);
  assert.deepEqual(full.primary.map((source) => source.name), ['BalancedFull', 'FullOnly']);
  assert.deepEqual(balanced.primary.map((source) => source.effectiveTimeoutSecs), [15, 1]);
  assert.deepEqual(full.primary.map((source) => source.effectiveTimeoutSecs), [1, 15]);
  assert.deepEqual(balanced.fallback, []);
  assert.deepEqual(full.fallback, []);

  const fullPreview = buildSearchRoutingPreview(rows, makeRoutingDraft({ defaultMode: 'full' }));
  assert.equal(
    fullPreview.searchModes.find((modePreview) => modePreview.mode === 'full')?.isDefault,
    true,
  );
  assert.equal(
    fullPreview.searchModes.find((modePreview) => modePreview.mode === 'balanced')?.isDefault,
    false,
  );
});

test('buildSearchRoutingPreview excludes disabled sources and pure readers from web_search', () => {
  const rows = [
    searchRow('enabled', 'Enabled', 0, { reads: false }),
    searchRow('disabled', 'Disabled', 1, {}, { enabled: false }),
    searchRow('github', 'GitHub', 2, {
      sourceKey: 'builtin:search-x:github',
      reads: true,
      searches: false,
      readPriority: true,
    }),
  ];
  const preview = buildSearchRoutingPreview(
    rows,
    makeRoutingDraft({ defaultMode: 'fast', fastTimeoutSecs: 5 }),
  );
  for (const modePreview of preview.searchModes) {
    assert.deepEqual(modePreview.primary.map((source) => source.name), ['Enabled']);
    assert.deepEqual(modePreview.fallback, []);
  }
  assert.deepEqual(preview.fetch.map((source) => source.name), ['GitHub']);
});

test('buildSearchRoutingPreview mirrors fetch_candidates ordering and name matching', () => {
  const rows = [
    searchRow('github', 'GitHub', 0, {
      sourceKey: 'builtin:search-x:github',
      reads: true,
      searches: false,
      readPriority: true,
    }),
    searchRow('firecrawl', 'Firecrawl', 1),
    searchRow('keenable', 'Keenable', 2),
    searchRow('tavily', 'Tavily', 3, {}, { timeoutSecs: 0 }),
    searchRow('exa', 'Exa', 4),
    searchRow('disabled-reader', 'DisabledReader', 5, {}, { enabled: false }),
    searchRow('search-only', 'SearchOnly', 6, { reads: false, searches: true }),
  ];
  const preview = buildSearchRoutingPreview(
    rows,
    makeRoutingDraft({
      fetchOrder: [
        ' keenable ',
        '',
        'keenable',
        'builtin:search-x:exa',
        'tinyfish',
        'disabled-reader',
      ],
    }),
  );
  assert.deepEqual(
    preview.fetch.map((item) => [item.sourceKey, item.name, item.readPriority, item.timeoutSecs]),
    [
      ['builtin:search-x:github', 'GitHub', true, 15],
      ['builtin:search-x:keenable', 'Keenable', false, 15],
      ['builtin:search-x:exa', 'Exa', false, 15],
      ['builtin:search-x:firecrawl', 'Firecrawl', false, 15],
      ['builtin:search-x:tavily', 'Tavily', false, 1],
    ],
  );
});

test('buildSearchRoutingPreview keeps an explicitly listed priority reader in place', () => {
  const rows = [
    searchRow('github', 'GitHub', 0, {
      sourceKey: 'builtin:search-x:github',
      reads: true,
      searches: false,
      readPriority: true,
    }),
    searchRow('firecrawl', 'Firecrawl', 1),
    searchRow('keenable', 'Keenable', 2),
  ];
  const preview = buildSearchRoutingPreview(
    rows,
    makeRoutingDraft({ fetchOrder: ['firecrawl', 'builtin:search-x:github'] }),
  );
  assert.deepEqual(preview.fetch.map((item) => item.name), [
    'Firecrawl',
    'GitHub',
    'Keenable',
  ]);
  assert.equal(preview.fetch[1].readPriority, true);
  assert.equal(preview.fetch[0].readPriority, false);
});

test('buildSearchRoutingPreview returns empty chains when nothing is enabled', () => {
  const emptyPreview = buildSearchRoutingPreview([], makeRoutingDraft({ defaultMode: 'fast' }));
  assert.deepEqual(emptyPreview.searchModes.map((modePreview) => modePreview.mode), [
    'fast',
    'balanced',
    'full',
  ]);
  assert.equal(emptyPreview.searchModes[0].strategy, 'serial');
  assert.equal(emptyPreview.searchModes[0].isDefault, true);
  assert.equal(emptyPreview.searchModes[0].timeoutCapSecs, 5);
  assert.equal(emptyPreview.searchModes[1].timeoutCapSecs, null);
  for (const modePreview of emptyPreview.searchModes) {
    assert.deepEqual(modePreview.primary, []);
    assert.deepEqual(modePreview.fallback, []);
  }
  assert.deepEqual(emptyPreview.fetch, []);

  const disabledRows = [
    searchRow('disabled-search', 'DisabledSearch', 0, {}, { enabled: false }),
    searchRow('disabled-reader', 'DisabledReader', 1, { reads: true }, { enabled: false }),
  ];
  const disabledPreview = buildSearchRoutingPreview(
    disabledRows,
    makeRoutingDraft({ defaultMode: 'full', fetchOrder: ['disabled-reader'] }),
  );
  for (const modePreview of disabledPreview.searchModes) {
    assert.deepEqual(modePreview.primary, []);
    assert.deepEqual(modePreview.fallback, []);
  }
  assert.deepEqual(disabledPreview.fetch, []);
});

test('buildSearchRoutingPreview dedupes fetchOrder entries naming the same source by searchId and sourceKey', () => {
  const rows = [
    searchRow('github', 'GitHub', 0, { readPriority: true }),
    searchRow('firecrawl', 'Firecrawl', 1),
    searchRow('keenable', 'Keenable', 2),
  ];
  const preview = buildSearchRoutingPreview(
    rows,
    makeRoutingDraft({
      fetchOrder: ['keenable', 'builtin:search-x:keenable', 'firecrawl'],
    }),
  );
  assert.deepEqual(
    preview.fetch.map((item) => item.sourceKey),
    [
      'builtin:search-x:github',
      'builtin:search-x:keenable',
      'builtin:search-x:firecrawl',
    ],
  );
  assert.equal(
    preview.fetch.filter((item) => item.sourceKey === 'builtin:search-x:keenable').length,
    1,
  );
});

test('buildSearchRoutingPreview keeps fallbackOnly readers in the fetch chain', () => {
  const rows = [
    searchRow(
      'github',
      'GitHub',
      0,
      { reads: true, searches: false, readPriority: true, fallbackOnly: true },
      { fallbackOnly: true },
    ),
    searchRow('firecrawl', 'Firecrawl', 1),
    searchRow(
      'tavily',
      'Tavily',
      2,
      { fallbackOnly: true },
      { fallbackOnly: true },
    ),
  ];
  const preview = buildSearchRoutingPreview(
    rows,
    makeRoutingDraft({ defaultMode: 'balanced', fetchOrder: ['tavily'] }),
  );
  assert.deepEqual(
    preview.fetch.map((item) => [item.sourceKey, item.name]),
    [
      ['builtin:search-x:github', 'GitHub'],
      ['builtin:search-x:tavily', 'Tavily'],
      ['builtin:search-x:firecrawl', 'Firecrawl'],
    ],
  );
  // fallbackOnly only affects web_search ordering; it never hides a reader from web_fetch.
  const balanced = preview.searchModes.find((modePreview) => modePreview.mode === 'balanced');
  assert.deepEqual(balanced?.primary.map((item) => item.name), ['Firecrawl']);
  assert.deepEqual(balanced?.fallback.map((item) => item.name), ['Tavily']);
});

test('Tools Center column defs decouple default minimum widths from shrink limits', () => {
  const sourceDefs = new Map(
    SEARCH_SOURCES_TABLE_COLUMN_DEFS.map((column) => [column.key, column]),
  );
  const sourceExpected = [
    ['source', 200, 100],
    ['capabilities', 108, 56],
    ['modes', 168, 72],
    ['fallbackOnly', 72, 46],
    ['order', 72, 52],
    ['timeout', 88, 60],
    ['enabled', 60, 44],
    ['actions', 84, 52],
  ] as const;
  for (const [key, defaultMinWidth, minWidth] of sourceExpected) {
    assert.equal(sourceDefs.get(key)?.defaultMinWidth, defaultMinWidth, `${key} defaultMinWidth`);
    assert.equal(sourceDefs.get(key)?.minWidth, minWidth, `${key} minWidth`);
  }

  const mcpDefs = new Map(
    MCP_TOOLS_TABLE_COLUMN_DEFS.map((column) => [column.key, column]),
  );
  const mcpExpected = [
    ['tool', 190, 96],
    ['plugin', 140, 80],
    ['description', 220, 100],
    ['tags', 128, 64],
  ] as const;
  for (const [key, defaultMinWidth, minWidth] of mcpExpected) {
    assert.equal(mcpDefs.get(key)?.defaultMinWidth, defaultMinWidth, `${key} defaultMinWidth`);
    assert.equal(mcpDefs.get(key)?.minWidth, minWidth, `${key} minWidth`);
  }
});

test('Tools Center column width specs use the shrink lower bounds', () => {
  assert.deepEqual(SEARCH_SOURCES_TABLE_COLUMN_SPECS.source, { minWidth: 100 });
  assert.deepEqual(SEARCH_SOURCES_TABLE_COLUMN_SPECS.capabilities, { minWidth: 56 });
  assert.deepEqual(SEARCH_SOURCES_TABLE_COLUMN_SPECS.modes, { minWidth: 72 });
  assert.deepEqual(SEARCH_SOURCES_TABLE_COLUMN_SPECS.fallbackOnly, { minWidth: 46 });
  assert.deepEqual(SEARCH_SOURCES_TABLE_COLUMN_SPECS.order, { minWidth: 52 });
  assert.deepEqual(SEARCH_SOURCES_TABLE_COLUMN_SPECS.timeout, { minWidth: 60 });
  assert.deepEqual(SEARCH_SOURCES_TABLE_COLUMN_SPECS.enabled, { minWidth: 44 });
  assert.deepEqual(SEARCH_SOURCES_TABLE_COLUMN_SPECS.actions, { minWidth: 52 });

  assert.deepEqual(MCP_TOOLS_TABLE_COLUMN_SPECS.tool, { minWidth: 96 });
  assert.deepEqual(MCP_TOOLS_TABLE_COLUMN_SPECS.plugin, { minWidth: 80 });
  assert.deepEqual(MCP_TOOLS_TABLE_COLUMN_SPECS.description, { minWidth: 100 });
  assert.deepEqual(MCP_TOOLS_TABLE_COLUMN_SPECS.tags, { minWidth: 64 });
});

test('buildSearchSourcesTableGridLayout keeps the default baseline before customization', () => {
  assert.deepEqual(buildSearchSourcesTableGridLayout(), {
    gridTemplateColumns:
      'minmax(200px, 1.6fr) 108px 168px 72px 72px 88px 60px 84px',
    minWidth: 946,
  });
});

test('buildSearchSourcesTableGridLayout shrinks fixed columns and actions to their lower bounds', () => {
  assert.deepEqual(
    buildSearchSourcesTableGridLayout({ capabilities: 56, modes: 72, actions: 52 }),
    {
      gridTemplateColumns:
        'minmax(200px, 1.6fr) 56px 72px 72px 72px 88px 60px 52px',
      minWidth: 766,
    },
  );
  assert.deepEqual(
    buildSearchSourcesTableGridLayout({
      source: 100,
      capabilities: 56,
      modes: 72,
      fallbackOnly: 46,
      order: 52,
      timeout: 60,
      enabled: 44,
      actions: 52,
    }),
    {
      gridTemplateColumns: '100px 56px 72px 46px 52px 60px 44px 52px',
      minWidth: 576,
    },
  );
});

test('buildSearchSourcesTableGridLayout clamps custom widths to the shrink bounds', () => {
  assert.deepEqual(
    buildSearchSourcesTableGridLayout({
      source: 10,
      capabilities: 10,
      modes: 10,
      fallbackOnly: 10,
      order: 10,
      timeout: 10,
      enabled: 10,
      actions: 10,
    }),
    {
      gridTemplateColumns: '100px 56px 72px 46px 52px 60px 44px 52px',
      minWidth: 576,
    },
  );
  assert.deepEqual(
    buildSearchSourcesTableGridLayout({ capabilities: 10, modes: 10, actions: 10 }),
    {
      gridTemplateColumns:
        'minmax(200px, 1.6fr) 56px 72px 72px 72px 88px 60px 52px',
      minWidth: 766,
    },
  );
  assert.deepEqual(buildSearchSourcesTableGridLayout({ source: 9999 }), {
    gridTemplateColumns: '1200px 108px 168px 72px 72px 88px 60px 84px',
    minWidth: 1946,
  });
});

test('buildMcpToolsTableGridLayout keeps the default baseline before customization', () => {
  assert.deepEqual(buildMcpToolsTableGridLayout(), {
    gridTemplateColumns:
      'minmax(190px, 1.15fr) minmax(140px, 0.9fr) minmax(220px, 1.7fr) 128px',
    minWidth: 732,
  });
});

test('buildMcpToolsTableGridLayout shrinks columns and tags to their lower bounds', () => {
  assert.deepEqual(buildMcpToolsTableGridLayout({ description: 100, tags: 64 }), {
    gridTemplateColumns:
      'minmax(190px, 1.15fr) minmax(140px, 0.9fr) 100px 64px',
    minWidth: 548,
  });
  assert.deepEqual(
    buildMcpToolsTableGridLayout({ tool: 96, plugin: 80, description: 100, tags: 64 }),
    {
      gridTemplateColumns: '96px 80px 100px 64px',
      minWidth: 394,
    },
  );
});

test('buildMcpToolsTableGridLayout clamps custom widths to the shrink bounds', () => {
  assert.deepEqual(
    buildMcpToolsTableGridLayout({ tool: 10, plugin: 10, description: 10, tags: 10 }),
    {
      gridTemplateColumns: '96px 80px 100px 64px',
      minWidth: 394,
    },
  );
  assert.deepEqual(buildMcpToolsTableGridLayout({ tags: 64 }), {
    gridTemplateColumns:
      'minmax(190px, 1.15fr) minmax(140px, 0.9fr) minmax(220px, 1.7fr) 64px',
    minWidth: 668,
  });
  assert.deepEqual(buildMcpToolsTableGridLayout({ description: 9999 }), {
    gridTemplateColumns:
      'minmax(190px, 1.15fr) minmax(140px, 0.9fr) 1200px 128px',
    minWidth: 1712,
  });
});
