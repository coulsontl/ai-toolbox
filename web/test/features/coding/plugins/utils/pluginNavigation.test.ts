/// <reference types="node" />

import assert from 'node:assert/strict';
import test from 'node:test';

import type { RegisteredPluginPage } from '../../../../../services/pluginsApi.ts';
import { buildPluginPageTabKey } from '../../../../../utils/codingTabOrder.ts';
import {
  DEFAULT_PLUGINS_PATH,
  getLastPluginsPath,
  getPluginsButtonTargetPath,
  isPluginsPathPinnedToTopTab,
  PLUGIN_ACCOUNTS_TAB_KEY,
  PLUGIN_ROUTES_TAB_KEY,
  rememberLastPluginsPath,
  resetPluginsNavigationHistoryForTest,
  resolveMatchedPluginPage,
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

test('resolveMatchedPluginPage matches an explicit page and falls back to the first page', () => {
  assert.equal(resolveMatchedPluginPage('/plugins/page/demo/stats', PAGES), PAGES[1]);
  assert.equal(resolveMatchedPluginPage('/plugins/page/demo', PAGES), PAGES[0]);
  assert.equal(resolveMatchedPluginPage('/plugins/page/demo/missing', PAGES), null);
  assert.equal(resolveMatchedPluginPage('/plugins/page/unknown', PAGES), null);
  assert.equal(resolveMatchedPluginPage('/plugins/accounts', PAGES), null);
});

test('resolveMatchedPluginPage decodes percent-encoded local-path plugin ids', () => {
  const localPluginId = '\\\\?\\D:\\GitHub\\demo-plugin';
  const pages = [makePage(localPluginId, 'notes')];
  const pathname = `/plugins/page/${encodeURIComponent(localPluginId)}/notes`;

  assert.equal(resolveMatchedPluginPage(pathname, pages), pages[0]);
});

test('resolvePluginTopTabKeyForPath maps accounts and routes shortcuts', () => {
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/accounts'), PLUGIN_ACCOUNTS_TAB_KEY);
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/accounts/detail'), PLUGIN_ACCOUNTS_TAB_KEY);
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/routes'), PLUGIN_ROUTES_TAB_KEY);
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/routes/extra'), PLUGIN_ROUTES_TAB_KEY);
});

test('resolvePluginTopTabKeyForPath returns null for non-shortcut plugin routes', () => {
  for (const pathname of [
    '/plugins',
    '/plugins/installed',
    '/plugins/api-keys',
    '/plugins/personas',
    '/plugins/market',
    '/plugins/runtime',
    '/plugins/logs',
    '/settings',
  ]) {
    assert.equal(resolvePluginTopTabKeyForPath(pathname), null, pathname);
  }
});

test('resolvePluginTopTabKeyForPath resolves page routes against registered pages', () => {
  assert.equal(
    resolvePluginTopTabKeyForPath('/plugins/page/demo/stats', PAGES),
    buildPluginPageTabKey('demo', 'stats'),
  );
  // An omitted page id resolves to the plugin's first registered page.
  assert.equal(
    resolvePluginTopTabKeyForPath('/plugins/page/demo', PAGES),
    buildPluginPageTabKey('demo', 'notes'),
  );
  // An unknown page does not resolve when the registry is known.
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/page/demo/missing', PAGES), null);
  // Without a registry, an explicit page id still yields its key.
  assert.equal(
    resolvePluginTopTabKeyForPath('/plugins/page/demo/missing'),
    buildPluginPageTabKey('demo', 'missing'),
  );
  // Without a registry or page id there is nothing to resolve.
  assert.equal(resolvePluginTopTabKeyForPath('/plugins/page/demo'), null);
});

test('resolvePluginTopTabKeyForPath encodes local-path ids in the returned key', () => {
  const localPluginId = '\\\\?\\D:\\GitHub\\demo-plugin';
  const key = resolvePluginTopTabKeyForPath(
    `/plugins/page/${encodeURIComponent(localPluginId)}/notes`,
  );

  assert.equal(key, buildPluginPageTabKey(localPluginId, 'notes'));
  assert.equal(key?.includes('\\'), false);
});

test('isPluginsPathPinnedToTopTab checks the resolved key against visibleTabs', () => {
  const pageKey = buildPluginPageTabKey('demo', 'notes');

  assert.equal(isPluginsPathPinnedToTopTab('/plugins/accounts', ['pluginAccounts']), true);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/accounts', []), false);
  assert.equal(
    isPluginsPathPinnedToTopTab('/plugins/accounts?provider=demo', ['pluginAccounts']),
    true,
  );
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/routes', ['pluginRoutes']), true);
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/installed', ['plugins']), false);
  assert.equal(
    isPluginsPathPinnedToTopTab('/plugins/page/demo/notes', [pageKey], PAGES),
    true,
  );
  assert.equal(isPluginsPathPinnedToTopTab('/plugins/page/demo/notes', [], PAGES), false);
  assert.equal(
    isPluginsPathPinnedToTopTab('/plugins/page/demo', [pageKey], PAGES),
    true,
  );
});

test('getPluginsButtonTargetPath defaults to the installed tab', () => {
  resetPluginsNavigationHistoryForTest();

  assert.equal(getPluginsButtonTargetPath([]), DEFAULT_PLUGINS_PATH);
});

test('rememberLastPluginsPath ignores /plugins and non-plugin routes', () => {
  resetPluginsNavigationHistoryForTest();

  rememberLastPluginsPath('/plugins');
  rememberLastPluginsPath('/settings');

  assert.equal(getLastPluginsPath(), DEFAULT_PLUGINS_PATH);
  assert.equal(getPluginsButtonTargetPath([]), DEFAULT_PLUGINS_PATH);
});

test('getPluginsButtonTargetPath restores the last unpinned route including query', () => {
  resetPluginsNavigationHistoryForTest();

  rememberLastPluginsPath('/plugins/market');
  rememberLastPluginsPath('/plugins/accounts?provider=demo');

  // The tool returns to the last visited route while it is not a top tab.
  assert.equal(getPluginsButtonTargetPath([]), '/plugins/accounts?provider=demo');
  // Once that route is pinned, it falls back to the last unpinned route.
  assert.equal(getPluginsButtonTargetPath(['pluginAccounts']), '/plugins/market');
});

test('getPluginsButtonTargetPath records unpinned candidates when the predicate says so', () => {
  resetPluginsNavigationHistoryForTest();

  rememberLastPluginsPath('/plugins/accounts', () => false);
  rememberLastPluginsPath('/plugins/routes', () => true);

  assert.equal(getPluginsButtonTargetPath(['pluginRoutes']), '/plugins/accounts');
});

test('getPluginsButtonTargetPath falls back to installed when every remembered route is pinned', () => {
  resetPluginsNavigationHistoryForTest();

  rememberLastPluginsPath('/plugins/accounts', () => false);
  rememberLastPluginsPath('/plugins/routes', () => true);

  assert.equal(
    getPluginsButtonTargetPath(['pluginAccounts', 'pluginRoutes']),
    DEFAULT_PLUGINS_PATH,
  );
});

test('getPluginsButtonTargetPath treats pinned plugin pages as top tabs', () => {
  resetPluginsNavigationHistoryForTest();
  const pageKey = buildPluginPageTabKey('demo', 'notes');

  rememberLastPluginsPath('/plugins/market', () => false);
  // An omitted pageId route still preserves the previous unpinned target when pinned.
  rememberLastPluginsPath('/plugins/page/demo', (pathname) =>
    isPluginsPathPinnedToTopTab(pathname, [pageKey], PAGES));
  assert.equal(getPluginsButtonTargetPath([pageKey], PAGES), '/plugins/market');

  rememberLastPluginsPath('/plugins/page/demo/notes', () => true);
  assert.equal(getPluginsButtonTargetPath([pageKey], PAGES), '/plugins/market');

  rememberLastPluginsPath('/plugins/page/demo/notes', () => false);
  assert.equal(
    getPluginsButtonTargetPath([], PAGES),
    '/plugins/page/demo/notes',
  );
  assert.equal(getPluginsButtonTargetPath([pageKey], PAGES), DEFAULT_PLUGINS_PATH);
});
