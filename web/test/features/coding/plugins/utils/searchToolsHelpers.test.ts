/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';
import type {
  InstalledPluginRecord,
  PluginSearchSourceView,
} from '../../../../../services/pluginsApi.ts';

import {
  BUILTIN_SEARCH_X_CONFIG_PAGE_ID,
  BUILTIN_SEARCH_X_SPEC,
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
