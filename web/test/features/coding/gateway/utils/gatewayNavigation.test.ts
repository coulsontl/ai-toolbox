import assert from 'node:assert/strict';
import test from 'node:test';

import {
  DEFAULT_GATEWAY_PATH,
  GATEWAY_REQUESTS_TAB_KEY,
  GATEWAY_STANDALONE_TAB_PREFIX,
  GATEWAY_STATISTICS_TAB_KEY,
  getGatewayButtonTargetPath,
  getGatewayPathForTab,
  getGatewayStandaloneRequestsPath,
  getGatewayStandaloneStatisticsPath,
  getLastGatewayPath,
  isGatewayPath,
  isGatewayPathPinnedToTopTab,
  isStandaloneGatewayTabPath,
  rememberLastGatewayPath,
  resetGatewayNavigationHistoryForTest,
  resolveGatewayTabFromPath,
  resolveGatewayTopTabKeyForPath,
} from '../../../../../features/coding/gateway/utils/gatewayNavigation.ts';

test('gateway navigation resolves default path and tab paths', () => {
  assert.equal(DEFAULT_GATEWAY_PATH, '/gateway/statistics');
  assert.equal(getGatewayPathForTab('statistics'), '/gateway/statistics');
  assert.equal(getGatewayPathForTab('requests'), '/gateway/requests');
  assert.equal(getGatewayPathForTab('settings'), '/gateway/settings');
});

test('gateway navigation resolves active tab from path', () => {
  assert.equal(resolveGatewayTabFromPath('/gateway'), 'statistics');
  assert.equal(resolveGatewayTabFromPath('/gateway/statistics'), 'statistics');
  assert.equal(resolveGatewayTabFromPath('/gateway/requests'), 'requests');
  assert.equal(resolveGatewayTabFromPath('/gateway/settings'), 'settings');
  assert.equal(resolveGatewayTabFromPath('/gateway/settings/profile'), 'settings');
});

test('resolveGatewayTabFromPath strips the standalone /tab segment before matching', () => {
  assert.equal(resolveGatewayTabFromPath('/gateway/tab/statistics'), 'statistics');
  assert.equal(resolveGatewayTabFromPath('/gateway/tab/requests'), 'requests');
  assert.equal(resolveGatewayTabFromPath('/gateway/tab/settings'), 'settings');
  assert.equal(resolveGatewayTabFromPath('/gateway/tab/statistics?x=1'), 'statistics');
  assert.equal(resolveGatewayTabFromPath('/gateway/tab/requests#detail'), 'requests');
  assert.equal(resolveGatewayTabFromPath('/gateway/tab'), 'statistics');
  // A non-standalone route whose segment merely starts with `/tab` stays untouched.
  assert.equal(resolveGatewayTabFromPath('/gateway/tabbed'), 'statistics');
});

test('gateway path detection only matches gateway route namespace', () => {
  assert.equal(isGatewayPath('/gateway'), true);
  assert.equal(isGatewayPath('/gateway/settings'), true);
  assert.equal(isGatewayPath('/gateway/tab/statistics'), true);
  assert.equal(isGatewayPath('/gateway-settings'), false);
  assert.equal(isGatewayPath('/images'), false);
});

test('isStandaloneGatewayTabPath detects only /gateway/tab/* pathnames', () => {
  assert.equal(GATEWAY_STANDALONE_TAB_PREFIX, '/gateway/tab');
  for (const pathname of [
    '/gateway/tab',
    '/gateway/tab/statistics',
    '/gateway/tab/requests',
    '/gateway/tab/settings',
  ]) {
    assert.equal(isStandaloneGatewayTabPath(pathname), true, pathname);
  }
  for (const pathname of [
    '/gateway',
    '/gateway/statistics',
    '/gateway/requests',
    '/gateway/settings',
    '/gateway/tabbed',
    '/gateway/tab-extra',
    '/settings',
  ]) {
    assert.equal(isStandaloneGatewayTabPath(pathname), false, pathname);
  }
});

test('standalone path builders produce /gateway/tab routes', () => {
  assert.equal(getGatewayStandaloneStatisticsPath(), '/gateway/tab/statistics');
  assert.equal(getGatewayStandaloneRequestsPath(), '/gateway/tab/requests');
});

test('resolveGatewayTopTabKeyForPath maps only standalone statistics and requests shortcuts', () => {
  assert.equal(
    resolveGatewayTopTabKeyForPath('/gateway/tab/statistics'),
    GATEWAY_STATISTICS_TAB_KEY,
  );
  assert.equal(
    resolveGatewayTopTabKeyForPath('/gateway/tab/statistics/extra'),
    GATEWAY_STATISTICS_TAB_KEY,
  );
  assert.equal(
    resolveGatewayTopTabKeyForPath('/gateway/tab/statistics?preset=all'),
    GATEWAY_STATISTICS_TAB_KEY,
  );
  assert.equal(
    resolveGatewayTopTabKeyForPath('/gateway/tab/requests'),
    GATEWAY_REQUESTS_TAB_KEY,
  );
  assert.equal(
    resolveGatewayTopTabKeyForPath('/gateway/tab/requests/extra'),
    GATEWAY_REQUESTS_TAB_KEY,
  );
  // settings, the bare /gateway/tab prefix, and non-tab paths never resolve.
  for (const pathname of [
    '/gateway',
    '/gateway/statistics',
    '/gateway/requests',
    '/gateway/settings',
    '/gateway/tab',
    '/gateway/tab/settings',
    '/gateway/tabbed',
    '/settings',
  ]) {
    assert.equal(resolveGatewayTopTabKeyForPath(pathname), null, pathname);
  }
});

test('isGatewayPathPinnedToTopTab only treats standalone paths as top tabs', () => {
  assert.equal(isGatewayPathPinnedToTopTab('/gateway/tab/statistics', ['gatewayStatistics']), true);
  assert.equal(isGatewayPathPinnedToTopTab('/gateway/tab/statistics', []), false);
  assert.equal(
    isGatewayPathPinnedToTopTab('/gateway/tab/statistics?preset=all', ['gatewayStatistics']),
    true,
  );
  assert.equal(isGatewayPathPinnedToTopTab('/gateway/tab/requests', ['gatewayRequests']), true);
  assert.equal(isGatewayPathPinnedToTopTab('/gateway/tab/requests', ['gatewayStatistics']), false);
  assert.equal(isGatewayPathPinnedToTopTab('/gateway/tab/settings', ['gatewayRequests']), false);
  assert.equal(isGatewayPathPinnedToTopTab('/gateway/tab', ['gatewayStatistics']), false);

  // Management paths are owned by the Gateway button, never a top tab.
  assert.equal(isGatewayPathPinnedToTopTab('/gateway/statistics', ['gatewayStatistics']), false);
  assert.equal(isGatewayPathPinnedToTopTab('/gateway/requests', ['gatewayRequests']), false);
  assert.equal(isGatewayPathPinnedToTopTab('/gateway/settings', ['gatewayStatistics']), false);
});

test('getGatewayButtonTargetPath defaults to the statistics tab', () => {
  resetGatewayNavigationHistoryForTest();

  assert.equal(getGatewayButtonTargetPath(), DEFAULT_GATEWAY_PATH);
});

test('rememberLastGatewayPath ignores /gateway, non-gateway routes, and standalone tabs', () => {
  resetGatewayNavigationHistoryForTest();

  rememberLastGatewayPath('/gateway');
  rememberLastGatewayPath('/settings');
  rememberLastGatewayPath('/gateway-settings');
  rememberLastGatewayPath('/gateway/tab/statistics');
  rememberLastGatewayPath('/gateway/tab/requests');
  rememberLastGatewayPath('/gateway/tab/settings');

  assert.equal(getLastGatewayPath(), DEFAULT_GATEWAY_PATH);
  assert.equal(getGatewayButtonTargetPath(), DEFAULT_GATEWAY_PATH);
});

test('rememberLastGatewayPath remembers only gateway management routes with query', () => {
  resetGatewayNavigationHistoryForTest();

  rememberLastGatewayPath('/gateway/requests');
  rememberLastGatewayPath('/gateway/settings?section=network');

  assert.equal(getLastGatewayPath(), '/gateway/settings?section=network');
  assert.equal(getGatewayButtonTargetPath(), '/gateway/settings?section=network');

  // Visiting a standalone top-bar tab never replaces the management target.
  rememberLastGatewayPath('/gateway/tab/statistics');
  rememberLastGatewayPath('/gateway/tab/requests');

  assert.equal(getLastGatewayPath(), '/gateway/settings?section=network');
  assert.equal(getGatewayButtonTargetPath(), '/gateway/settings?section=network');
});
