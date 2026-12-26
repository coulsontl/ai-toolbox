/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';
import type { MarketPluginListing } from '../../../../../services/pluginsApi.ts';

import {
  filterMarketListings,
  formatCompactCount,
  getMarketInstallSpec,
  getMarketListingKey,
  GITHUB_DISCOVER_MARKET_ID,
  isBuiltinMarketListing,
  isGithubInstallSpec,
  MARKET_PAGE_SIZE,
  resolveMarketExternalLink,
  resolveMarketInstallCommand,
  type MarketKindFilter,
} from '../../../../../features/coding/plugins/utils/marketHelpers.ts';

const listing = (
  patch: Partial<MarketPluginListing> = {},
): MarketPluginListing => ({
  package: '@magpie-community/opencode-qoder-auth',
  name: 'Qoder',
  icon: '',
  providers: ['qoder'],
  community: false,
  kind: 'provider',
  summary: {},
  marketIds: ['magpie-community'],
  installed: false,
  description: 'Sign in to Qoder from OpenCode.',
  ...patch,
});

test('market helpers expose the frozen discover source id and page size', () => {
  assert.equal(GITHUB_DISCOVER_MARKET_ID, 'magpie-github-discover');
  assert.equal(MARKET_PAGE_SIZE, 100);
});

test('isBuiltinMarketListing recognizes builtin packages, specs and builtin agents', () => {
  assert.equal(
    isBuiltinMarketListing(
      listing({ package: 'builtin:search-x', installSpec: 'builtin:search-x' }),
    ),
    true,
  );
  assert.equal(
    isBuiltinMarketListing(listing({ package: 'builtin:search-x', installSpec: null })),
    true,
  );
  assert.equal(
    isBuiltinMarketListing(listing({ package: 'other', installSpec: ' builtin:search-x ' })),
    true,
  );
  assert.equal(
    isBuiltinMarketListing(
      listing({ package: 'builtin:antigravity_app', builtinAgentId: 'antigravity_app' }),
    ),
    true,
  );
  assert.equal(isBuiltinMarketListing(listing()), false);
  assert.equal(isBuiltinMarketListing(listing({ installSpec: 'github:owner/repo' })), false);
});

test('getMarketListingKey and getMarketInstallSpec prefer a trimmed installSpec', () => {
  const githubListing = listing({ installSpec: '  github:owner/repo  ' });
  assert.equal(getMarketListingKey(githubListing), 'github:owner/repo');
  assert.equal(getMarketInstallSpec(githubListing), 'github:owner/repo');

  const npmListing = listing();
  assert.equal(getMarketListingKey(npmListing), '@magpie-community/opencode-qoder-auth');
  assert.equal(getMarketInstallSpec(npmListing), '@magpie-community/opencode-qoder-auth');

  const blankSpec = listing({ installSpec: '   ' });
  assert.equal(getMarketListingKey(blankSpec), '@magpie-community/opencode-qoder-auth');
  assert.equal(getMarketInstallSpec(blankSpec), '@magpie-community/opencode-qoder-auth');
});

test('isGithubInstallSpec only accepts github-prefixed specs', () => {
  assert.equal(isGithubInstallSpec('github:owner/repo'), true);
  assert.equal(isGithubInstallSpec('  github:owner/repo  '), true);
  assert.equal(isGithubInstallSpec('GITHUB:owner/repo'), true);
  assert.equal(isGithubInstallSpec('GitHub:owner/repo#main:plugins/foo'), true);
  assert.equal(isGithubInstallSpec('npm:@scope/pkg'), false);
  assert.equal(isGithubInstallSpec('owner/repo'), false);
  assert.equal(isGithubInstallSpec(''), false);
  assert.equal(isGithubInstallSpec('   '), false);
  assert.equal(isGithubInstallSpec(null), false);
  assert.equal(isGithubInstallSpec(undefined), false);
});

test('formatCompactCount compacts thousands and millions', () => {
  assert.equal(formatCompactCount(0), '0');
  assert.equal(formatCompactCount(7), '7');
  assert.equal(formatCompactCount(999), '999');
  assert.equal(formatCompactCount(1000), '1k');
  assert.equal(formatCompactCount(1200), '1.2k');
  assert.equal(formatCompactCount(12000), '12k');
  assert.equal(formatCompactCount(12345), '12.3k');
  assert.equal(formatCompactCount(100000), '100k');
  assert.equal(formatCompactCount(104000), '104k');
  assert.equal(formatCompactCount(1_000_000), '1M');
  assert.equal(formatCompactCount(1_200_000), '1.2M');
  assert.equal(formatCompactCount(1_040_000), '1M');
  assert.equal(formatCompactCount(12_345_678), '12.3M');
});

test('formatCompactCount promotes rounded values across unit boundaries', () => {
  assert.equal(formatCompactCount(999.5), '1k');
  assert.equal(formatCompactCount(999.6), '1k');
  assert.equal(formatCompactCount(999.95), '1k');
  assert.equal(formatCompactCount(999_499), '999k');
  assert.equal(formatCompactCount(999_500), '1M');
  assert.equal(formatCompactCount(999_999), '1M');
});

test('formatCompactCount treats invalid and negative values as zero', () => {
  assert.equal(formatCompactCount(-1), '0');
  assert.equal(formatCompactCount(-12345), '0');
  assert.equal(formatCompactCount(Number.NaN), '0');
  assert.equal(formatCompactCount(Number.POSITIVE_INFINITY), '0');
  assert.equal(formatCompactCount(Number.NEGATIVE_INFINITY), '0');
});

test('resolveMarketExternalLink prefers GitHub repositories for GitHub installs', () => {
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({
        installSpec: 'github:owner/repo',
        repository: 'https://github.com/owner/repo',
      }),
    ),
    { kind: 'github', url: 'https://github.com/owner/repo' },
  );
  assert.deepEqual(
    resolveMarketExternalLink(listing({ installSpec: 'github:owner/repo' })),
    { kind: 'github', url: 'https://github.com/owner/repo' },
  );
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({
        installSpec: 'github:owner/repo',
        repository: 'https://github.com/override/repo',
      }),
    ),
    { kind: 'github', url: 'https://github.com/override/repo' },
  );
});

test('resolveMarketExternalLink treats unverified listings with a repository as GitHub', () => {
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({
        unverified: true,
        repository: 'https://github.com/owner/repo',
      }),
    ),
    { kind: 'github', url: 'https://github.com/owner/repo' },
  );
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({
        unverified: true,
        repository: 'https://github.com/owner/repo',
        installSpec: null,
      }),
    ),
    { kind: 'github', url: 'https://github.com/owner/repo' },
  );
  assert.deepEqual(resolveMarketExternalLink(listing({ unverified: true })), {
    kind: 'npm',
    url:
      'https://www.npmjs.com/package/@magpie-community/opencode-qoder-auth',
  });
});

test('resolveMarketExternalLink falls back to npm and hides built-in agents', () => {
  assert.deepEqual(resolveMarketExternalLink(listing()), {
    kind: 'npm',
    url:
      'https://www.npmjs.com/package/@magpie-community/opencode-qoder-auth',
  });
  assert.equal(resolveMarketExternalLink(listing({ package: '   ' })), null);
  assert.equal(
    resolveMarketExternalLink(listing({ package: '', unverified: true })),
    null,
  );
  assert.equal(
    resolveMarketExternalLink(
      listing({
        builtinAgentId: 'antigravity_app',
        package: 'builtin:antigravity_app',
      }),
    ),
    null,
  );
});

test('resolveMarketExternalLink and resolveMarketInstallCommand treat builtin packages as registry-less', () => {
  const searchX = listing({
    package: 'builtin:search-x',
    installSpec: 'builtin:search-x',
    name: 'SearchX',
    providers: [],
  });
  assert.equal(resolveMarketExternalLink(searchX), null);
  assert.equal(resolveMarketInstallCommand(searchX), null);

  const prefixOnlyPackage = listing({ package: 'builtin:search-x', installSpec: null });
  assert.equal(resolveMarketExternalLink(prefixOnlyPackage), null);
  assert.equal(resolveMarketInstallCommand(prefixOnlyPackage), null);

  const prefixOnlySpec = listing({ package: 'placeholder', installSpec: 'builtin:search-x' });
  assert.equal(resolveMarketExternalLink(prefixOnlySpec), null);
  assert.equal(resolveMarketInstallCommand(prefixOnlySpec), null);
});

test('resolveMarketInstallCommand formats GitHub and npm commands', () => {
  assert.equal(
    resolveMarketInstallCommand(
      listing({ installSpec: '  github:owner/repo  ', package: 'placeholder' }),
    ),
    'bun add github:owner/repo',
  );
  assert.equal(
    resolveMarketInstallCommand(listing()),
    'npm install @magpie-community/opencode-qoder-auth',
  );
  assert.equal(
    resolveMarketInstallCommand(
      listing({ unverified: true, repository: 'https://github.com/owner/repo' }),
    ),
    'npm install @magpie-community/opencode-qoder-auth',
  );
  assert.equal(
    resolveMarketInstallCommand(listing({ installSpec: 'npm:ignored' })),
    'npm install @magpie-community/opencode-qoder-auth',
  );
  assert.equal(resolveMarketInstallCommand(listing({ package: '   ' })), null);
  assert.equal(
    resolveMarketInstallCommand(
      listing({ builtinAgentId: 'antigravity_app', package: 'builtin:antigravity_app' }),
    ),
    null,
  );
});

test('resolveMarketExternalLink maps GitHub monorepo refs and subdirectories to tree URLs', () => {
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({ package: '', installSpec: 'github:owner/repo#main:plugins/foo' }),
    ),
    { kind: 'github', url: 'https://github.com/owner/repo/tree/main/plugins/foo' },
  );
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({ package: '', installSpec: 'github:owner/repo#:plugins/foo' }),
    ),
    { kind: 'github', url: 'https://github.com/owner/repo/tree/HEAD/plugins/foo' },
  );
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({ package: '', installSpec: 'github:owner/repo#main' }),
    ),
    { kind: 'github', url: 'https://github.com/owner/repo/tree/main' },
  );
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({ package: 'placeholder', installSpec: 'github:owner/repo#main:plugins/foo' }),
    ),
    { kind: 'github', url: 'https://github.com/owner/repo/tree/main/plugins/foo' },
  );
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({ package: '', installSpec: 'GITHUB:owner/repo#main:plugins/foo' }),
    ),
    { kind: 'github', url: 'https://github.com/owner/repo/tree/main/plugins/foo' },
  );
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({ package: '', installSpec: 'GitHub:owner/repo#:plugins/foo' }),
    ),
    { kind: 'github', url: 'https://github.com/owner/repo/tree/HEAD/plugins/foo' },
  );
});

test('resolveMarketExternalLink links git sources and package-less listings to http(s) repositories', () => {
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({
        package: '',
        installSpec: 'git+http://10.0.0.10:3101/group/repo.git#main:modelscope',
        repository: 'http://10.0.0.10:3101/group/repo',
      }),
    ),
    { kind: 'github', url: 'http://10.0.0.10:3101/group/repo' },
  );
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({
        package: 'internal-plugin',
        installSpec: 'gitlab:owner/repo',
        repository: 'https://gitlab.example.com/owner/repo',
      }),
    ),
    { kind: 'github', url: 'https://gitlab.example.com/owner/repo' },
  );
  // A package-less listing (e.g. a git install record) with a self-hosted
  // repository URL keeps a clickable link.
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({
        package: '',
        repository: 'https://git.internal.example.com/team/repo',
      }),
    ),
    { kind: 'github', url: 'https://git.internal.example.com/team/repo' },
  );
  // Non-http(s) repositories are never offered as browser links.
  assert.equal(
    resolveMarketExternalLink(
      listing({ package: '', repository: 'git+ssh://git@host/repo.git' }),
    ),
    null,
  );
  assert.equal(
    resolveMarketExternalLink(
      listing({ package: '', repository: 'javascript:alert(1)' }),
    ),
    null,
  );
  assert.equal(
    resolveMarketExternalLink(
      listing({
        package: '',
        installSpec: 'git+ssh://git@host/repo.git',
        repository: 'git+ssh://git@host/repo.git',
      }),
    ),
    null,
  );
  // Built-in listings stay registry-less even when a repository is present.
  assert.equal(
    resolveMarketExternalLink(
      listing({ package: 'builtin:search-x', repository: 'https://example.com/repo' }),
    ),
    null,
  );
  // An unverified listing with an invalid repository still falls back to npm.
  assert.deepEqual(
    resolveMarketExternalLink(
      listing({ unverified: true, repository: 'not a url' }),
    ),
    {
      kind: 'npm',
      url: 'https://www.npmjs.com/package/@magpie-community/opencode-qoder-auth',
    },
  );
});

test('resolveMarketInstallCommand points monorepo and non-GitHub git specs at the aitoolbox CLI', () => {
  assert.equal(
    resolveMarketInstallCommand(
      listing({ package: '', installSpec: 'github:owner/repo#main:plugins/foo' }),
    ),
    'aitoolbox plugin install github:owner/repo#main:plugins/foo',
  );
  assert.equal(
    resolveMarketInstallCommand(
      listing({ package: '', installSpec: 'github:owner/repo#:plugins/foo' }),
    ),
    'aitoolbox plugin install github:owner/repo#:plugins/foo',
  );
  // Uppercase/mixed-case GitHub prefixes follow the same subdirectory branch.
  assert.equal(
    resolveMarketInstallCommand(
      listing({ package: '', installSpec: 'GITHUB:owner/repo#main:plugins/foo' }),
    ),
    'aitoolbox plugin install GITHUB:owner/repo#main:plugins/foo',
  );
  assert.equal(
    resolveMarketInstallCommand(
      listing({ package: '', installSpec: 'GITHUB:owner/repo' }),
    ),
    'bun add GITHUB:owner/repo',
  );
  // A ref-only GitHub spec still works with Bun.
  assert.equal(
    resolveMarketInstallCommand(
      listing({ package: '', installSpec: 'github:owner/repo#main' }),
    ),
    'bun add github:owner/repo#main',
  );
  assert.equal(
    resolveMarketInstallCommand(
      listing({
        package: '',
        installSpec: 'git+https://host.example.com/group/repo.git#main:plugins/foo',
      }),
    ),
    'aitoolbox plugin install git+https://host.example.com/group/repo.git#main:plugins/foo',
  );
  assert.equal(
    resolveMarketInstallCommand(
      listing({
        package: '',
        installSpec: 'git+http://10.0.0.10:3101/group/repo.git#main:modelscope',
      }),
    ),
    'aitoolbox plugin install git+http://10.0.0.10:3101/group/repo.git#main:modelscope',
  );
  assert.equal(
    resolveMarketInstallCommand(
      listing({ package: '', installSpec: 'gitlab:owner/repo' }),
    ),
    'aitoolbox plugin install gitlab:owner/repo',
  );
  assert.equal(
    resolveMarketInstallCommand(
      listing({ package: '', installSpec: 'bitbucket:owner/repo' }),
    ),
    'aitoolbox plugin install bitbucket:owner/repo',
  );
  assert.equal(
    resolveMarketInstallCommand(
      listing({ package: '', installSpec: 'git+ssh://git@github.com/owner/repo.git#main' }),
    ),
    'aitoolbox plugin install git+ssh://git@github.com/owner/repo.git#main',
  );
  assert.equal(
    resolveMarketInstallCommand(
      listing({ package: '', installSpec: 'https://git.example.com/owner/repo.git' }),
    ),
    'aitoolbox plugin install https://git.example.com/owner/repo.git',
  );
});

test('filterMarketListings returns every listing for the all kind and empty options', () => {
  const listings = [
    listing({ package: 'pkg-provider', kind: 'provider' }),
    listing({ package: 'pkg-middleware', kind: 'middleware' }),
    listing({ package: 'pkg-page', kind: 'page' }),
    listing({ package: 'pkg-agent', kind: 'agent' }),
    listing({ package: 'pkg-extension', kind: 'extension' }),
  ];
  assert.deepEqual(filterMarketListings(listings), listings);
  assert.deepEqual(filterMarketListings(listings, { kind: 'all' }), listings);
});

test('filterMarketListings matches provider and middleware listings inclusively', () => {
  const listings = [
    listing({ package: 'provider', kind: 'provider' }),
    listing({ package: 'both', kind: 'both' }),
    listing({ package: 'middleware', kind: 'middleware' }),
    listing({ package: 'page', kind: 'page' }),
    listing({ package: 'agent', kind: 'agent' }),
    listing({ package: 'extension', kind: 'extension' }),
  ];
  const packagesFor = (kind: MarketKindFilter) =>
    filterMarketListings(listings, { kind }).map((item) => item.package);

  assert.deepEqual(packagesFor('provider'), ['provider', 'both']);
  assert.deepEqual(packagesFor('middleware'), ['both', 'middleware']);
  assert.deepEqual(packagesFor('page'), ['page']);
  assert.deepEqual(packagesFor('agent'), ['agent']);
  assert.deepEqual(packagesFor('extension'), ['extension']);
});

test('filterMarketListings resolves listing kind aliases like the Rust enum', () => {
  const matches = (kind: string, filter: MarketKindFilter) =>
    filterMarketListings([listing({ package: 'candidate', kind })], { kind: filter }).length === 1;

  assert.equal(matches('', 'provider'), true);
  assert.equal(matches('tools', 'provider'), true);
  assert.equal(matches(' TOOLS ', 'provider'), true);
  assert.equal(matches('hooks', 'middleware'), true);
  assert.equal(matches(' Hooks ', 'middleware'), true);
  assert.equal(matches('hooks', 'provider'), false);
  assert.equal(matches('privacy', 'extension'), true);
  assert.equal(matches('privacy', 'provider'), false);
  assert.equal(matches('both', 'provider'), true);
  assert.equal(matches('both', 'middleware'), true);
  assert.equal(matches('both', 'page'), false);
  assert.equal(matches('mystery', 'all'), true);
  for (const filter of ['provider', 'middleware', 'page', 'agent', 'extension'] as const) {
    assert.equal(matches('mystery', filter), false);
    assert.equal(matches('unknown', filter), false);
  }
});

test('filterMarketListings scopes to one market, drops built-ins and keeps npm hits', () => {
  const listings = [
    listing({ package: 'in-market', marketIds: ['market-a'] }),
    listing({ package: 'other-market', marketIds: ['market-b'] }),
    listing({ package: 'multi-market', marketIds: ['market-b', 'market-a'] }),
    listing({ package: 'npm-hit', marketIds: [] }),
    listing({
      package: 'builtin:search-x',
      installSpec: 'builtin:search-x',
      marketIds: [],
    }),
    listing({
      package: 'builtin:agent',
      builtinAgentId: 'agent',
      marketIds: ['market-a'],
    }),
  ];
  const packagesFor = (marketId: string) =>
    filterMarketListings(listings, { marketId }).map((item) => item.package);

  assert.deepEqual(packagesFor('market-a'), ['in-market', 'multi-market', 'npm-hit']);
  assert.deepEqual(packagesFor(' market-a '), ['in-market', 'multi-market', 'npm-hit']);
  // Blank and `all` values leave the market filter inactive.
  assert.deepEqual(packagesFor('   '), listings.map((item) => item.package));
  assert.deepEqual(packagesFor('all'), listings.map((item) => item.package));
});

test('filterMarketListings searches every listing text field case-insensitively', () => {
  const listings = [
    listing({
      package: 'pkg-alpha',
      name: 'Alpha',
      description: 'desc-one',
      kind: 'provider',
      providers: ['provA'],
    }),
    listing({
      package: 'pkg-beta',
      name: 'Beta',
      description: 'desc-two',
      kind: 'middleware',
      owner: 'OwnerMatch',
      providers: [],
    }),
    listing({
      package: 'pkg-gamma',
      name: 'Gamma',
      description: 'desc-three',
      kind: 'page',
      installSpec: 'github:SpecMatch/repo',
      repository: 'https://example.com/RepoMatch',
      summary: { zh: '中文摘要', en: 'SummaryMatch' },
      providers: [],
    }),
  ];
  const packagesFor = (search: string) =>
    filterMarketListings(listings, { search }).map((item) => item.package);

  assert.deepEqual(packagesFor('PKG-ALPHA'), ['pkg-alpha']);
  assert.deepEqual(packagesFor('alpha'), ['pkg-alpha']);
  assert.deepEqual(packagesFor('desc-two'), ['pkg-beta']);
  assert.deepEqual(packagesFor('middleware'), ['pkg-beta']);
  assert.deepEqual(packagesFor('ownermatch'), ['pkg-beta']);
  assert.deepEqual(packagesFor('specmatch'), ['pkg-gamma']);
  assert.deepEqual(packagesFor('repomatch'), ['pkg-gamma']);
  assert.deepEqual(packagesFor('中文摘要'), ['pkg-gamma']);
  assert.deepEqual(packagesFor('summarymatch'), ['pkg-gamma']);
  assert.deepEqual(packagesFor('prova'), ['pkg-alpha']);
  assert.deepEqual(packagesFor('   '), ['pkg-alpha', 'pkg-beta', 'pkg-gamma']);
});

test('filterMarketListings combines kind, market and search filters', () => {
  const listings = [
    listing({
      package: 'market-provider',
      name: 'Qoder Auth',
      kind: 'provider',
      marketIds: ['market-a'],
    }),
    listing({
      package: 'market-middleware',
      name: 'Qoder Middleware',
      kind: 'middleware',
      marketIds: ['market-a'],
    }),
    listing({
      package: 'other-provider',
      name: 'Qoder Other',
      kind: 'provider',
      marketIds: ['market-b'],
    }),
  ];
  assert.deepEqual(
    filterMarketListings(listings, {
      kind: 'provider',
      marketId: 'market-a',
      search: 'qoder',
    }).map((item) => item.package),
    ['market-provider'],
  );
});
