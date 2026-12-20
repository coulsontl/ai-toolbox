/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';
import type {
  InstalledPluginRecord,
  MarketPluginListing,
} from '../../../../../services/pluginsApi.ts';

import {
  resolveInstalledPluginListing,
  resolveInstalledPluginName,
} from '../../../../../features/coding/plugins/utils/installedPluginMarket.ts';

const installedPlugin = (
  patch: Partial<InstalledPluginRecord> = {},
): InstalledPluginRecord => ({
  id: 'plugin-qoder',
  spec: 'npm:@magpie-community/opencode-qoder-auth',
  packageName: '@magpie-community/opencode-qoder-auth',
  displayName: '',
  version: '1.2.3',
  kind: 'provider',
  enabled: true,
  sourceType: 'npm',
  marketId: null,
  localPath: '/plugins/opencode-qoder-auth',
  middlewareEntry: '',
  hasProviderEntry: true,
  providers: ['qoder'],
  options: null,
  summary: { en: 'Qoder auth', 'zh-CN': 'Qoder 授权' },
  icon: '',
  installedAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
  ...patch,
});

const marketListing = (
  patch: Partial<MarketPluginListing> = {},
): MarketPluginListing => ({
  package: '@magpie-community/opencode-qoder-auth',
  name: 'Qoder',
  icon: '',
  providers: ['qoder'],
  community: true,
  kind: 'provider',
  summary: {},
  marketIds: ['magpie-community'],
  installed: false,
  installedVersion: null,
  latestVersion: '1.3.0',
  description: 'Sign in to Qoder from OpenCode.',
  ...patch,
});

const options = { description: 'Installed locally' };

test('resolveInstalledPluginName prefers market name, then display name, package and id', () => {
  const plugin = installedPlugin({ displayName: '  Qoder Auth  ' });

  assert.equal(resolveInstalledPluginName(plugin, marketListing({ name: '  Qoder  ' })), 'Qoder');
  assert.equal(resolveInstalledPluginName(plugin, marketListing({ name: '   ' })), 'Qoder Auth');
  assert.equal(resolveInstalledPluginName(plugin, null), 'Qoder Auth');
  assert.equal(
    resolveInstalledPluginName(installedPlugin()),
    '@magpie-community/opencode-qoder-auth',
  );
  assert.equal(
    resolveInstalledPluginName(installedPlugin({ packageName: '' })),
    'plugin-qoder',
  );
});

test('resolveInstalledPluginListing marks an existing market listing as installed', () => {
  const listing = marketListing({
    installed: false,
    installedVersion: '0.9.0',
    latestVersion: '2.0.0',
  });

  const resolved = resolveInstalledPluginListing(installedPlugin(), listing, options);

  assert.notEqual(resolved, listing);
  assert.equal(resolved.installed, true);
  assert.equal(resolved.installedVersion, '1.2.3');
  assert.equal(resolved.latestVersion, '2.0.0');
  assert.equal(resolved.name, 'Qoder');
  assert.equal(resolved.package, listing.package);
  // The market cache itself is never mutated.
  assert.equal(listing.installed, false);
  assert.equal(listing.installedVersion, '0.9.0');
});

test('resolveInstalledPluginListing falls back to the market version when the record has none', () => {
  const listing = marketListing({ installed: false, installedVersion: '0.9.0' });

  assert.equal(
    resolveInstalledPluginListing(installedPlugin({ version: '' }), listing, options)
      .installedVersion,
    '0.9.0',
  );
  assert.equal(
    resolveInstalledPluginListing(
      installedPlugin({ version: '' }),
      marketListing({ installedVersion: null }),
      options,
    ).installedVersion,
    null,
  );
});

test('resolveInstalledPluginListing builds an npm listing when the market has no entry', () => {
  const resolved = resolveInstalledPluginListing(
    installedPlugin({ displayName: 'Qoder Auth' }),
    undefined,
    options,
  );

  assert.equal(resolved.package, '@magpie-community/opencode-qoder-auth');
  assert.equal(resolved.name, 'Qoder Auth');
  assert.equal(resolved.kind, 'provider');
  assert.deepEqual(resolved.summary, { en: 'Qoder auth', 'zh-CN': 'Qoder 授权' });
  assert.deepEqual(resolved.providers, ['qoder']);
  assert.equal(resolved.community, false);
  assert.deepEqual(resolved.marketIds, []);
  assert.equal(resolved.installed, true);
  assert.equal(resolved.installedVersion, '1.2.3');
  assert.equal(resolved.latestVersion, '1.2.3');
  assert.equal(resolved.description, 'Installed locally');
  assert.equal(resolved.builtinAgentId, null);
  assert.equal(resolved.installSpec, null);
  assert.equal(resolved.repository, null);
  assert.equal(resolved.homepage, null);
  assert.equal(resolved.license, null);
  assert.equal(resolved.npmPublished, null);
  assert.equal(resolved.distPublished, null);
});

test('resolveInstalledPluginListing keeps the package for GitHub installs and maps the market id', () => {
  const resolved = resolveInstalledPluginListing(
    installedPlugin({ sourceType: 'github', marketId: 'magpie-community' }),
    null,
    options,
  );

  assert.equal(resolved.package, '@magpie-community/opencode-qoder-auth');
  assert.equal(resolved.installSpec, 'npm:@magpie-community/opencode-qoder-auth');
  assert.equal(resolved.repository, null);
  assert.deepEqual(resolved.marketIds, ['magpie-community']);
  assert.equal(resolved.builtinAgentId, null);
});

test('resolveInstalledPluginListing maps a GitHub install spec to its repository', () => {
  const resolved = resolveInstalledPluginListing(
    installedPlugin({
      sourceType: 'github',
      spec: 'github:owner/repo',
      packageName: 'magpie-plugin-repo',
    }),
    null,
    options,
  );

  assert.equal(resolved.package, 'magpie-plugin-repo');
  assert.equal(resolved.installSpec, 'github:owner/repo');
  assert.equal(resolved.repository, 'https://github.com/owner/repo');
  assert.equal(resolved.builtinAgentId, null);
});

test('resolveInstalledPluginListing hides registry data for local and built-in plugins', () => {
  const local = resolveInstalledPluginListing(
    installedPlugin({ sourceType: 'local', packageName: 'my-local-plugin' }),
    null,
    options,
  );
  assert.equal(local.package, '');
  assert.equal(local.builtinAgentId, null);

  // Real installed built-in agent shape: `id` is prefixed, but the bare
  // manifest id lives in `packageName` and matches the market entry.
  const builtin = resolveInstalledPluginListing(
    installedPlugin({
      id: 'agent:antigravity_app',
      spec: 'builtin:antigravity_app',
      sourceType: 'builtin',
      kind: 'agent',
      packageName: 'antigravity_app',
      displayName: 'Antigravity',
      summary: {},
    }),
    null,
    { description: 'Built-in agent' },
  );
  assert.equal(builtin.package, '');
  assert.equal(builtin.builtinAgentId, 'antigravity_app');
  assert.equal(builtin.name, 'Antigravity');
  assert.equal(builtin.description, 'Built-in agent');
  assert.equal(builtin.kind, 'agent');
});

test('resolveInstalledPluginListing keeps builtin SearchX out of the agent branch', () => {
  const searchX = resolveInstalledPluginListing(
    installedPlugin({
      id: 'builtin:search-x',
      spec: 'builtin:search-x',
      sourceType: 'builtin',
      kind: 'provider',
      packageName: '@ai-toolbox/search-x',
      displayName: 'SearchX',
      summary: { en: 'Built-in search plugin' },
    }),
    null,
    { description: 'Built-in search plugin' },
  );

  assert.equal(searchX.package, '');
  assert.equal(searchX.installSpec, null);
  assert.equal(searchX.builtinAgentId, null);
  assert.equal(searchX.name, 'SearchX');
  assert.equal(searchX.kind, 'provider');
  assert.equal(searchX.installed, true);
  assert.equal(searchX.installedVersion, '1.2.3');
});

test('resolveInstalledPluginListing passes blank optional fields through unchanged', () => {
  const resolved = resolveInstalledPluginListing(
    installedPlugin({
      displayName: '',
      version: '',
      icon: '',
      providers: [],
      summary: {},
    }),
    null,
    { description: '' },
  );

  assert.equal(resolved.name, '@magpie-community/opencode-qoder-auth');
  assert.equal(resolved.icon, '');
  assert.deepEqual(resolved.providers, []);
  assert.deepEqual(resolved.summary, {});
  assert.equal(resolved.installedVersion, null);
  assert.equal(resolved.latestVersion, null);
  assert.equal(resolved.description, '');
  assert.deepEqual(resolved.marketIds, []);
});
