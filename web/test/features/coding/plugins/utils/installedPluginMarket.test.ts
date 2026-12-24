/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';
import type {
  InstalledPluginRecord,
  MarketPluginListing,
} from '../../../../../services/pluginsApi.ts';

import {
  gitRepositoryFromSpec,
  githubRepositoryFromSpec,
  hasRegistryPackage,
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

test('resolveInstalledPluginName prefers an explicit magpie name over stale or package-degraded market names', () => {
  const anyrouter = installedPlugin({
    packageName: '@magpie-community/anyrouter-auth',
    displayName: '  AnyRouter  ',
  });

  // A market cache that degraded to the package name must not hide the
  // plugin's own human-readable name.
  assert.equal(
    resolveInstalledPluginName(
      anyrouter,
      marketListing({ name: '@magpie-community/anyrouter-auth' }),
    ),
    'AnyRouter',
  );
  // A stale market name also loses to the plugin's own declaration.
  assert.equal(
    resolveInstalledPluginName(anyrouter, marketListing({ name: 'OpenCode AnyRouter Auth' })),
    'AnyRouter',
  );
  assert.equal(resolveInstalledPluginName(anyrouter, null), 'AnyRouter');

  const gptFree = installedPlugin({
    packageName: '@magpie-community/gptfree-pool',
    displayName: 'GPTFree号池',
  });
  assert.equal(
    resolveInstalledPluginName(
      gptFree,
      marketListing({ name: '@magpie-community/gptfree-pool' }),
    ),
    'GPTFree号池',
  );
});

test('resolveInstalledPluginName falls back to market name when display name is empty or repeats the package name', () => {
  const emptyDisplayName = installedPlugin();

  assert.equal(
    resolveInstalledPluginName(emptyDisplayName, marketListing({ name: '  Qoder  ' })),
    'Qoder',
  );

  const repeatedPackageName = installedPlugin({
    displayName: '@magpie-community/opencode-qoder-auth',
  });
  assert.equal(
    resolveInstalledPluginName(repeatedPackageName, marketListing({ name: 'Qoder' })),
    'Qoder',
  );

  // Without a human-facing market name, fall back to display name, package
  // name, then the internal id.
  assert.equal(
    resolveInstalledPluginName(emptyDisplayName, marketListing({ name: '   ' })),
    '@magpie-community/opencode-qoder-auth',
  );
  assert.equal(
    resolveInstalledPluginName(repeatedPackageName, null),
    '@magpie-community/opencode-qoder-auth',
  );
  assert.equal(
    resolveInstalledPluginName(emptyDisplayName),
    '@magpie-community/opencode-qoder-auth',
  );
  assert.equal(
    resolveInstalledPluginName(
      installedPlugin({ displayName: '  ', packageName: '' }),
      marketListing({ name: '' }),
    ),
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

test('resolveInstalledPluginListing keeps local metadata when cached market fields are empty or stale', () => {
  const plugin = installedPlugin({
    displayName: 'AnyRouter',
    packageName: '@magpie-community/anyrouter-auth',
    spec: 'npm:@magpie-community/anyrouter-auth',
    icon: 'local-icon',
    providers: ['anyrouter'],
    summary: { en: 'Local summary', 'zh-CN': '本地简介' },
    version: '1.4.0',
  });
  const listing = marketListing({
    package: '@magpie-community/anyrouter-auth',
    name: '@magpie-community/anyrouter-auth',
    icon: '   ',
    providers: [],
    summary: { en: '  ', 'zh-CN': '' },
    installed: false,
    installedVersion: '1.3.0',
    latestVersion: '1.3.0',
  });

  const resolved = resolveInstalledPluginListing(plugin, listing, {
    description: 'Installed locally',
    latestVersion: ' 1.5.0 ',
  });

  assert.equal(resolved.name, 'AnyRouter');
  assert.equal(resolved.icon, 'local-icon');
  assert.deepEqual(resolved.providers, ['anyrouter']);
  assert.deepEqual(resolved.summary, { en: 'Local summary', 'zh-CN': '本地简介' });
  assert.equal(resolved.package, '@magpie-community/anyrouter-auth');
  assert.equal(resolved.installed, true);
  assert.equal(resolved.installedVersion, '1.4.0');
  assert.equal(resolved.latestVersion, '1.5.0');
  assert.equal(resolved.description, listing.description);
});

test('resolveInstalledPluginListing uses non-empty market metadata and keeps version precedence', () => {
  const plugin = installedPlugin({
    displayName: '',
    icon: 'local-icon',
    providers: ['qoder'],
    summary: { en: 'Local summary' },
    version: '1.2.3',
  });
  const listing = marketListing({
    name: 'Qoder',
    icon: 'market-icon',
    providers: ['qoder-market'],
    summary: { en: 'Market summary' },
    installedVersion: '1.1.0',
    latestVersion: '1.3.0',
  });

  const merged = resolveInstalledPluginListing(plugin, listing, {
    description: '',
    latestVersion: '   ',
  });

  assert.equal(merged.name, 'Qoder');
  assert.equal(merged.icon, 'market-icon');
  assert.deepEqual(merged.providers, ['qoder-market']);
  assert.deepEqual(merged.summary, { en: 'Market summary' });
  assert.equal(merged.installedVersion, '1.2.3');
  // A blank detected version falls back to the cached listing version.
  assert.equal(merged.latestVersion, '1.3.0');
  // A detected version wins over the cached listing version.
  assert.equal(
    resolveInstalledPluginListing(plugin, listing, {
      description: '',
      latestVersion: '1.4.0',
    }).latestVersion,
    '1.4.0',
  );
  assert.equal(
    resolveInstalledPluginListing(plugin, marketListing({ latestVersion: null }), {
      description: '',
    }).latestVersion,
    null,
  );
});

test('resolveInstalledPluginListing uses the detected latest version without a market listing', () => {
  const detected = resolveInstalledPluginListing(installedPlugin(), undefined, {
    description: 'Installed locally',
    latestVersion: ' 2.1.0 ',
  });
  assert.equal(detected.latestVersion, '2.1.0');
  assert.equal(detected.installedVersion, '1.2.3');

  const blankDetected = resolveInstalledPluginListing(installedPlugin(), undefined, {
    description: 'Installed locally',
    latestVersion: '   ',
  });
  assert.equal(blankDetected.latestVersion, '1.2.3');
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

test('hasRegistryPackage keeps npm and GitHub installs out of local, built-in and git sources', () => {
  assert.equal(hasRegistryPackage('npm'), true);
  assert.equal(hasRegistryPackage('github'), true);
  assert.equal(hasRegistryPackage('git'), false);
  assert.equal(hasRegistryPackage('local'), false);
  assert.equal(hasRegistryPackage('builtin'), false);
});

test('githubRepositoryFromSpec maps monorepo ref and subdirectory forms', () => {
  assert.equal(
    githubRepositoryFromSpec('github:owner/repo'),
    'https://github.com/owner/repo',
  );
  assert.equal(
    githubRepositoryFromSpec('  github:owner/repo/  '),
    'https://github.com/owner/repo',
  );
  assert.equal(
    githubRepositoryFromSpec('github:owner/repo#main'),
    'https://github.com/owner/repo/tree/main',
  );
  assert.equal(
    githubRepositoryFromSpec('github:owner/repo#main:plugins/foo'),
    'https://github.com/owner/repo/tree/main/plugins/foo',
  );
  assert.equal(
    githubRepositoryFromSpec('github:owner/repo#:plugins/foo'),
    'https://github.com/owner/repo/tree/HEAD/plugins/foo',
  );
  assert.equal(
    githubRepositoryFromSpec('github:owner/repo#main:'),
    'https://github.com/owner/repo/tree/main',
  );
  assert.equal(
    githubRepositoryFromSpec('GitHub:owner/repo#main:plugins/foo'),
    'https://github.com/owner/repo/tree/main/plugins/foo',
  );

  assert.equal(githubRepositoryFromSpec('gitlab:owner/repo'), null);
  assert.equal(githubRepositoryFromSpec('github:'), null);
  assert.equal(githubRepositoryFromSpec('github:#main:plugins/foo'), null);
  assert.equal(githubRepositoryFromSpec(''), null);
});

test('gitRepositoryFromSpec resolves hosted definitions and browser-openable URLs', () => {
  assert.equal(
    gitRepositoryFromSpec('github:owner/repo#main:plugins/foo'),
    'https://github.com/owner/repo/tree/main/plugins/foo',
  );
  assert.equal(
    gitRepositoryFromSpec('gitlab:owner/repo'),
    'https://gitlab.com/owner/repo',
  );
  assert.equal(
    gitRepositoryFromSpec('gitlab:owner/repo#main'),
    'https://gitlab.com/owner/repo',
  );
  assert.equal(
    gitRepositoryFromSpec('gitlab:owner/repo#main:plugins/foo'),
    'https://gitlab.com/owner/repo/-/tree/main/plugins/foo',
  );
  assert.equal(
    gitRepositoryFromSpec('gitlab:owner/repo#:plugins/foo'),
    'https://gitlab.com/owner/repo/-/tree/HEAD/plugins/foo',
  );
  assert.equal(
    gitRepositoryFromSpec('bitbucket:owner/repo#main:plugins/foo'),
    'https://bitbucket.org/owner/repo',
  );

  // Web-openable Git URLs drop the `git+` wrapper, fragment and `.git`.
  assert.equal(
    gitRepositoryFromSpec('git+https://host.example.com/group/repo.git#main:plugins/foo'),
    'https://host.example.com/group/repo',
  );
  assert.equal(
    gitRepositoryFromSpec('git+http://10.0.0.10:3101/group/repo.git#main:modelscope'),
    'http://10.0.0.10:3101/group/repo',
  );
  assert.equal(
    gitRepositoryFromSpec('https://git.example.com/owner/repo.git#main:foo'),
    'https://git.example.com/owner/repo',
  );
  assert.equal(
    gitRepositoryFromSpec('http://git.example.com/owner/repo'),
    'http://git.example.com/owner/repo',
  );

  // SSH and bare git schemes cannot be opened in a browser.
  assert.equal(
    gitRepositoryFromSpec('git+ssh://git@github.com/owner/repo.git#main:plugins/foo'),
    null,
  );
  assert.equal(gitRepositoryFromSpec('git://git.example.com/owner/repo.git'), null);
  assert.equal(gitRepositoryFromSpec('git+file:///etc/passwd'), null);
  assert.equal(gitRepositoryFromSpec('https://host.example.com/'), null);
  assert.equal(gitRepositoryFromSpec('   '), null);
});

test('resolveInstalledPluginListing maps monorepo GitHub specs to tree URLs', () => {
  const resolved = resolveInstalledPluginListing(
    installedPlugin({
      sourceType: 'github',
      spec: 'github:owner/repo#main:plugins/foo',
      packageName: 'magpie-plugin-foo',
    }),
    null,
    options,
  );

  assert.equal(resolved.package, 'magpie-plugin-foo');
  assert.equal(resolved.installSpec, 'github:owner/repo#main:plugins/foo');
  assert.equal(resolved.repository, 'https://github.com/owner/repo/tree/main/plugins/foo');
});

test('resolveInstalledPluginListing keeps git install spec and repository without registry package', () => {
  const gitHubSubdir = resolveInstalledPluginListing(
    installedPlugin({
      sourceType: 'git',
      spec: 'github:owner/repo#main:plugins/foo',
      packageName: 'magpie-monorepo-plugin',
    }),
    null,
    options,
  );
  assert.equal(gitHubSubdir.package, '');
  assert.equal(gitHubSubdir.installSpec, 'github:owner/repo#main:plugins/foo');
  assert.equal(
    gitHubSubdir.repository,
    'https://github.com/owner/repo/tree/main/plugins/foo',
  );

  const intranetGit = resolveInstalledPluginListing(
    installedPlugin({
      sourceType: 'git',
      spec: 'git+http://10.0.0.10:3101/group/repo.git#main:modelscope',
      packageName: 'modelscope-plugin',
    }),
    null,
    options,
  );
  assert.equal(intranetGit.package, '');
  assert.equal(
    intranetGit.installSpec,
    'git+http://10.0.0.10:3101/group/repo.git#main:modelscope',
  );
  assert.equal(intranetGit.repository, 'http://10.0.0.10:3101/group/repo');

  const sshGit = resolveInstalledPluginListing(
    installedPlugin({
      sourceType: 'git',
      spec: 'git+ssh://git@github.com/owner/repo.git#main',
      packageName: 'ssh-plugin',
    }),
    null,
    options,
  );
  assert.equal(sshGit.package, '');
  assert.equal(sshGit.installSpec, 'git+ssh://git@github.com/owner/repo.git#main');
  assert.equal(sshGit.repository, null);

  const blankSpec = resolveInstalledPluginListing(
    installedPlugin({
      sourceType: 'git',
      spec: '   ',
      packageName: 'blank-plugin',
    }),
    null,
    options,
  );
  assert.equal(blankSpec.package, '');
  assert.equal(blankSpec.installSpec, null);
  assert.equal(blankSpec.repository, null);
});
