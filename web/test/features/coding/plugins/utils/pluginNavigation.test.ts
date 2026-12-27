/// <reference types="node" />

import assert from 'node:assert/strict';
import test from 'node:test';

import type { RegisteredPluginPage } from '../../../../../services/pluginsApi.ts';
import { buildPluginPageTabKey } from '../../../../../utils/codingTabOrder.ts';
import {
  buildPluginPageReturnState,
  DEFAULT_PLUGINS_PATH,
  DEFAULT_PLUGIN_TOOL_TAB,
  getLastPluginsPath,
  getPluginsButtonTargetPath,
  getPluginsCustomPagePath,
  getPluginsPathForTab,
  getPluginsStandaloneAccountsPath,
  getPluginsStandalonePagePath,
  getPluginsStandalonePersonasPath,
  getPluginsStandaloneRoutesPath,
  getPluginsStandaloneTasksPath,
  getPluginsToolTabPath,
  getPluginsToolsPath,
  isPluginsPathPinnedToTopTab,
  isStandalonePluginsTabPath,
  PLUGIN_ACCOUNTS_TAB_KEY,
  PLUGINS_STANDALONE_TAB_PREFIX,
  PLUGIN_PERSONAS_TAB_KEY,
  PLUGIN_ROUTES_TAB_KEY,
  PLUGIN_TABS,
  PLUGIN_TASKS_TAB_KEY,
  rememberLastPluginsPath,
  resetPluginsNavigationHistoryForTest,
  resolveMatchedPluginPage,
  resolvePluginPageReturnTarget,
  resolvePluginsRoute,
  resolvePluginsTabFromPath,
  resolvePluginToolTabFromPath,
  resolvePluginTopTabKeyForPath,
} from '../../../../../features/coding/plugins/utils/pluginNavigation.ts';

const makePage = (
  pluginId: string,
  pageId: string,
  overrides: Partial<RegisteredPluginPage> = {},
): RegisteredPluginPage => ({
  pluginId,
  pluginName: 'Demo Plugin',
  packageName: 'demo-plugin',
  pluginVersion: '1.0.0',
  pluginIcon: '',
  pageId,
  title: pageId,
  titles: {},
  keepAlive: false,
  permissions: [],
  ...overrides,
});

const PAGES = [
  makePage('demo', 'notes'),
  makePage('demo', 'stats'),
  makePage('other', 'main'),
];

test('isStandalonePluginsTabPath detects only /plugins/tab/* pathnames', () => {
  assert.equal(PLUGINS_STANDALONE_TAB_PREFIX, '/plugins/tab');
  for (const pathname of [
    '/plugins/tab',
    '/plugins/tab/accounts',
    '/plugins/tab/routes',
    '/plugins/tab/personas',
    '/plugins/tab/tasks',
    '/plugins/tab/page/demo/notes',
  ]) {
    assert.equal(isStandalonePluginsTabPath(pathname), true, pathname);
  }
  for (const pathname of [
    '/plugins',
    '/plugins/installed',
    '/plugins/accounts',
    '/plugins/routes',
    '/plugins/page/demo/notes',
    '/plugins/tabbed',
    '/settings',
  ]) {
    assert.equal(isStandalonePluginsTabPath(pathname), false, pathname);
  }
});

test('standalone path builders produce /plugins/tab routes', () => {
  assert.equal(getPluginsStandaloneAccountsPath(), '/plugins/tab/accounts');
  assert.equal(getPluginsStandaloneRoutesPath(), '/plugins/tab/routes');
  assert.equal(getPluginsStandalonePersonasPath(), '/plugins/tab/personas');
  assert.equal(getPluginsStandaloneTasksPath(), '/plugins/tab/tasks');
  assert.equal(getPluginsStandalonePagePath('demo', 'notes'), '/plugins/tab/page/demo/notes');
  assert.equal(getPluginsStandalonePagePath('demo'), '/plugins/tab/page/demo');
  assert.equal(getPluginsStandalonePagePath('demo', null), '/plugins/tab/page/demo');

  const localPluginId = '\\\\?\\D:\\GitHub\\demo-plugin';
  assert.equal(
    getPluginsStandalonePagePath(localPluginId, 'notes'),
    `/plugins/tab/page/${encodeURIComponent(localPluginId)}/notes`,
  );
  // Plugin-center management deep-links keep their original paths.
  assert.equal(getPluginsCustomPagePath('demo', 'notes'), '/plugins/page/demo/notes');
  assert.equal(getPluginsCustomPagePath('demo'), '/plugins/page/demo');
});

test('resolvePluginsRoute parses standalone and plugin-center paths alike', () => {
  assert.deepEqual(resolvePluginsRoute('/plugins/tab/accounts'), {
    kind: 'tab',
    tab: 'accounts',
  });
  assert.deepEqual(resolvePluginsRoute('/plugins/tab/routes'), {
    kind: 'tab',
    tab: 'routes',
  });
  assert.deepEqual(resolvePluginsRoute('/plugins/tab/personas'), {
    kind: 'tab',
    tab: 'personas',
  });
  assert.deepEqual(resolvePluginsRoute('/plugins/tab/tasks'), { kind: 'tab', tab: 'tasks' });
  assert.deepEqual(resolvePluginsRoute('/plugins/tab/page/demo/notes'), {
    kind: 'page',
    pluginId: 'demo',
    pageId: 'notes',
  });
  assert.deepEqual(resolvePluginsRoute('/plugins/tab/page/demo'), {
    kind: 'page',
    pluginId: 'demo',
    pageId: null,
  });
  assert.deepEqual(resolvePluginsRoute('/plugins/accounts'), {
    kind: 'tab',
    tab: 'accounts',
  });
  assert.deepEqual(resolvePluginsRoute('/plugins/page/demo/notes'), {
    kind: 'page',
    pluginId: 'demo',
    pageId: 'notes',
  });
});

test('resolveMatchedPluginPage matches explicit and first pages on standalone routes', () => {
  assert.equal(resolveMatchedPluginPage('/plugins/tab/page/demo/stats', PAGES), PAGES[1]);
  assert.equal(resolveMatchedPluginPage('/plugins/tab/page/demo', PAGES), PAGES[0]);
  assert.equal(resolveMatchedPluginPage('/plugins/tab/page/demo/missing', PAGES), null);
  assert.equal(resolveMatchedPluginPage('/plugins/tab/page/unknown', PAGES), null);
  assert.equal(resolveMatchedPluginPage('/plugins/tab/accounts', PAGES), null);
});

test('resolveMatchedPluginPage decodes percent-encoded local-path plugin ids', () => {
  const localPluginId = '\\\\?\\D:\\GitHub\\demo-plugin';
  const pages = [makePage(localPluginId, 'notes')];
  const pathname = `/plugins/tab/page/${encodeURIComponent(localPluginId)}/notes`;

  assert.equal(resolveMatchedPluginPage(pathname, pages), pages[0]);
});

test('resolvePluginTopTabKeyForPath maps only standalone accounts, routes, personas, and tasks shortcuts', () => {
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/tab/accounts'), PLUGIN_ACCOUNTS_TAB_KEY);
  assert.equal(
    resolvePluginTopTabKeyForPath('/plugins/tab/accounts/detail'),
    PLUGIN_ACCOUNTS_TAB_KEY,
  );
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/tab/routes'), PLUGIN_ROUTES_TAB_KEY);
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/tab/routes/extra'), PLUGIN_ROUTES_TAB_KEY);
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/tab/personas'), PLUGIN_PERSONAS_TAB_KEY);
  assert.equal(
    resolvePluginTopTabKeyForPath('/plugins/tab/personas/extra'),
    PLUGIN_PERSONAS_TAB_KEY,
  );
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/tab/tasks'), PLUGIN_TASKS_TAB_KEY);
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/tab/tasks/extra'), PLUGIN_TASKS_TAB_KEY);
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/tab/installed'), null);
});

test('resolvePluginTopTabKeyForPath ignores plugin-center management paths', () => {
  for (const pathname of [
    '/plugins',
    '/plugins/installed',
    '/plugins/accounts',
    '/plugins/accounts/detail',
    '/plugins/routes',
    '/plugins/routes/extra',
    '/plugins/api-keys',
    '/plugins/personas',
    '/plugins/market',
    '/plugins/runtime',
    '/plugins/logs',
    '/settings',
  ]) {
    assert.equal(resolvePluginTopTabKeyForPath(pathname), null, pathname);
  }
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/page/demo/stats', PAGES), null);
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/page/demo/stats'), null);
});

test('resolvePluginTopTabKeyForPath resolves standalone page routes against registered pages', () => {
  assert.equal(
    resolvePluginTopTabKeyForPath('/plugins/tab/page/demo/stats', PAGES),
    buildPluginPageTabKey('demo', 'stats'),
  );
  // An omitted page id resolves to the plugin's first registered page.
  assert.equal(
    resolvePluginTopTabKeyForPath('/plugins/tab/page/demo', PAGES),
    buildPluginPageTabKey('demo', 'notes'),
  );
  // An unknown page does not resolve when the registry is known.
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/tab/page/demo/missing', PAGES), null);
  // Without a registry, an explicit page id still yields its key.
  assert.equal(
    resolvePluginTopTabKeyForPath('/plugins/tab/page/demo/missing'),
    buildPluginPageTabKey('demo', 'missing'),
  );
  // Without a registry or page id there is nothing to resolve.
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/tab/page/demo'), null);
});

test('resolvePluginTopTabKeyForPath encodes local-path ids in the returned key', () => {
  const localPluginId = '\\\\?\\D:\\GitHub\\demo-plugin';
  const key = resolvePluginTopTabKeyForPath(
    `/plugins/tab/page/${encodeURIComponent(localPluginId)}/notes`,
  );

  assert.equal(key, buildPluginPageTabKey(localPluginId, 'notes'));
  assert.equal(key?.includes('\\'), false);
});

test('isPluginsPathPinnedToTopTab only treats standalone paths as top tabs', () => {
  const pageKey = buildPluginPageTabKey('demo', 'notes');

  assert.equal(isPluginsPathPinnedToTopTab('/plugins/tab/accounts', ['pluginAccounts']), true);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/tab/accounts', []), false);
  assert.equal(
    isPluginsPathPinnedToTopTab('/plugins/tab/accounts?provider=demo', ['pluginAccounts']),
    true,
  );
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/tab/routes', ['pluginRoutes']), true);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/tab/personas', ['pluginPersonas']), true);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/tab/personas', []), false);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/tab/tasks', ['pluginTasks']), true);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/tab/tasks', []), false);
  assert.equal(
    isPluginsPathPinnedToTopTab('/plugins/tab/page/demo/notes', [pageKey], PAGES),
    true,
  );
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/tab/page/demo/notes', [], PAGES), false);
  assert.equal(
    isPluginsPathPinnedToTopTab('/plugins/tab/page/demo', [pageKey], PAGES),
    true,
  );

  // Plugin-center management paths are owned by the Plugins button, never a top tab.
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/accounts', ['pluginAccounts']), false);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/routes', ['pluginRoutes']), false);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/personas', ['pluginPersonas']), false);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/tasks', ['pluginTasks']), false);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/page/demo/notes', [pageKey], PAGES), false);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/installed', ['plugins']), false);
});

test('getPluginsButtonTargetPath defaults to the installed tab', () => {
  resetPluginsNavigationHistoryForTest();

  assert.equal(getPluginsButtonTargetPath(), DEFAULT_PLUGINS_PATH);
});

test('rememberLastPluginsPath ignores /plugins, non-plugin routes, and standalone tabs', () => {
  resetPluginsNavigationHistoryForTest();

  rememberLastPluginsPath('/plugins');
  rememberLastPluginsPath('/settings');
  rememberLastPluginsPath('/plugins/tab/accounts');
  rememberLastPluginsPath('/plugins/tab/routes');
  rememberLastPluginsPath('/plugins/tab/personas');
  rememberLastPluginsPath('/plugins/tab/tasks');
  rememberLastPluginsPath('/plugins/tab/page/demo/notes');

  assert.equal(getLastPluginsPath(), DEFAULT_PLUGINS_PATH);
  assert.equal(getPluginsButtonTargetPath(), DEFAULT_PLUGINS_PATH);
});

test('rememberLastPluginsPath remembers only plugin-center management routes with query', () => {
  resetPluginsNavigationHistoryForTest();

  rememberLastPluginsPath('/plugins/market');
  rememberLastPluginsPath('/plugins/accounts?provider=demo');

  assert.equal(getLastPluginsPath(), '/plugins/accounts?provider=demo');
  assert.equal(getPluginsButtonTargetPath(), '/plugins/accounts?provider=demo');

  // Visiting a standalone top-bar tab never replaces the management target.
  rememberLastPluginsPath('/plugins/tab/accounts');
  rememberLastPluginsPath('/plugins/tab/personas');
  rememberLastPluginsPath('/plugins/tab/page/demo/notes');

  assert.equal(getLastPluginsPath(), '/plugins/accounts?provider=demo');
  assert.equal(getPluginsButtonTargetPath(), '/plugins/accounts?provider=demo');
});

test('PLUGIN_TABS places the Tools Center after model routes and before API keys', () => {
  const keys = PLUGIN_TABS.map((tab) => tab.key);
  const routesIndex = keys.indexOf('routes');
  const toolsIndex = keys.indexOf('tools');
  const apiKeysIndex = keys.indexOf('api-keys');

  assert.ok(routesIndex >= 0);
  assert.equal(toolsIndex, routesIndex + 1);
  assert.equal(apiKeysIndex, toolsIndex + 1);
  assert.equal(getPluginsPathForTab('tools'), '/plugins/tools');
  assert.equal(getPluginsToolsPath(), '/plugins/tools');
});

test('resolvePluginsRoute treats /plugins/tools and sub-paths as the tools tab', () => {
  for (const pathname of [
    '/plugins/tools',
    '/plugins/tools/',
    '/plugins/tools/search',
    '/plugins/tools/mcp',
    '/plugins/tools/mcp/extra',
    '/plugins/tab/tools/mcp',
  ]) {
    assert.deepEqual(resolvePluginsRoute(pathname), { kind: 'tab', tab: 'tools' }, pathname);
    assert.equal(resolvePluginsTabFromPath(pathname), 'tools', pathname);
  }
  assert.deepEqual(resolvePluginsRoute('/plugins/toolsets'), { kind: 'tab', tab: 'installed' });
});

test('resolvePluginToolTabFromPath defaults to search and resolves known sub-tabs', () => {
  assert.equal(DEFAULT_PLUGIN_TOOL_TAB, 'search');
  assert.equal(resolvePluginToolTabFromPath('/plugins/tools'), 'search');
  assert.equal(resolvePluginToolTabFromPath('/plugins/tools/'), 'search');
  assert.equal(resolvePluginToolTabFromPath('/plugins/tools/search'), 'search');
  assert.equal(resolvePluginToolTabFromPath('/plugins/tools/mcp'), 'mcp');
  assert.equal(resolvePluginToolTabFromPath('/plugins/tools/mcp/extra'), 'mcp');
  assert.equal(resolvePluginToolTabFromPath('/plugins/tools/unknown'), 'search');
  assert.equal(resolvePluginToolTabFromPath('/plugins/tools?x=1'), 'search');
  assert.equal(resolvePluginToolTabFromPath('/plugins/installed'), 'search');
  assert.equal(resolvePluginToolTabFromPath('/plugins/tab/tools/mcp'), 'mcp');
});

test('Tools Center path helpers build concrete tab URLs', () => {
  assert.equal(getPluginsToolTabPath('search'), '/plugins/tools/search');
  assert.equal(getPluginsToolTabPath('mcp'), '/plugins/tools/mcp');
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/tools/mcp'), null);
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/tab/tools/mcp'), null);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/tools/search', ['plugins']), false);
});

test('rememberLastPluginsPath keeps the Tools Center sub-tab', () => {
  resetPluginsNavigationHistoryForTest();

  rememberLastPluginsPath('/plugins/tools/mcp');

  assert.equal(getLastPluginsPath(), '/plugins/tools/mcp');
  assert.equal(getPluginsButtonTargetPath(), '/plugins/tools/mcp');
});

test('buildPluginPageReturnState builds a return state', () => {
  assert.deepEqual(
    buildPluginPageReturnState('/plugins/tools/search', 'tools-search'),
    { returnTo: '/plugins/tools/search', returnSource: 'tools-search' },
  );
});

test('resolvePluginPageReturnTarget accepts safe internal plugin return targets', () => {
  assert.deepEqual(
    resolvePluginPageReturnTarget({
      returnTo: '/plugins/tools/search',
      returnSource: 'tools-search',
    }),
    { returnTo: '/plugins/tools/search', returnSource: 'tools-search' },
  );
  assert.deepEqual(
    resolvePluginPageReturnTarget({
      returnTo: '/plugins/tab/tools/search?tab=1',
      returnSource: 'tools-search',
    }),
    { returnTo: '/plugins/tab/tools/search?tab=1', returnSource: 'tools-search' },
  );
  assert.deepEqual(
    resolvePluginPageReturnTarget({
      returnTo: '/plugins/installed',
      returnSource: 'installed',
    }),
    { returnTo: '/plugins/installed', returnSource: 'installed' },
  );
  assert.deepEqual(
    resolvePluginPageReturnTarget({
      returnTo: '/plugins/accounts?provider=demo',
      returnSource: 'accounts',
    }),
    { returnTo: '/plugins/accounts?provider=demo', returnSource: 'accounts' },
  );
  // Extra keys are dropped from the normalized result.
  assert.deepEqual(
    resolvePluginPageReturnTarget({
      returnTo: '/plugins/accounts',
      returnSource: 'accounts',
      extra: true,
    }),
    { returnTo: '/plugins/accounts', returnSource: 'accounts' },
  );
});

test('resolvePluginPageReturnTarget rejects unsafe, malformed, or self-loop targets', () => {
  for (const returnTo of [
    'https://evil.example/plugins/installed',
    'javascript:alert(1)',
    '//evil.example/plugins/installed',
    '/plugins//evil',
    '/plugins/page/builtin%3Asearch-x/config',
    '/plugins/page',
    '/plugins/page?x=1',
    '/plugins/page#top',
    '/plugins/tab/page/demo/config',
    '/plugins/tab/page',
    '/plugins/../settings',
    '/plugins/installed/../page/demo/config',
    '/plugins/\\evil.com',
    '/plugins/installed\r\n',
    '/plugins/installed ',
    '/plugins/%2e%2e/settings',
    '/plugins/%70age/demo',
    '/settings',
    '/plugins',
    '',
  ]) {
    assert.equal(
      resolvePluginPageReturnTarget({ returnTo, returnSource: 'accounts' }),
      null,
      returnTo,
    );
  }
});

test('resolvePluginPageReturnTarget rejects invalid sources and non-object states', () => {
  assert.equal(
    resolvePluginPageReturnTarget({ returnTo: '/plugins/installed', returnSource: 'unknown' }),
    null,
  );
  assert.equal(
    resolvePluginPageReturnTarget({ returnTo: '/plugins/installed' }),
    null,
  );
  assert.equal(
    resolvePluginPageReturnTarget({ returnTo: 42, returnSource: 'installed' }),
    null,
  );
  assert.equal(resolvePluginPageReturnTarget(null), null);
  assert.equal(resolvePluginPageReturnTarget(undefined), null);
  assert.equal(resolvePluginPageReturnTarget('installed'), null);
  assert.equal(resolvePluginPageReturnTarget(['/plugins/installed']), null);
});
