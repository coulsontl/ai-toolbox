/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';
import type { MarketPluginListing } from '../../../../../services/pluginsApi.ts';

import {
  formatCompactCount,
  getMarketInstallSpec,
  getMarketListingKey,
  GITHUB_DISCOVER_MARKET_ID,
  isBuiltinMarketListing,
  isGithubInstallSpec,
  MARKET_PAGE_SIZE,
  resolveMarketExternalLink,
  resolveMarketInstallCommand,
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
