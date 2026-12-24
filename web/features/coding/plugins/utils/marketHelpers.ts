/**
 * Pure helpers shared by the plugin market views and the installed plugins
 * list: stable listing identity, install specs, compact popularity counts and
 * external links / install commands.
 *
 * Zero React, Tauri or alias imports so the module loads directly in Node
 * tests via `--experimental-strip-types`.
 */

import type { MarketPluginListing } from '../../../../services/pluginsApi';
import { githubRepositoryFromSpec } from './installedPluginMarket';

/** Built-in market source that lists community repos discovered on GitHub. */
export const GITHUB_DISCOVER_MARKET_ID = 'magpie-github-discover';

/** Listings rendered per batch before the market page shows “load more”. */
export const MARKET_PAGE_SIZE = 100;

/** External link target shown by the market detail modal. */
export interface MarketExternalLink {
  kind: 'github' | 'npm';
  url: string;
}

const trimmed = (value: string | null | undefined): string => (value ?? '').trim();

const trimZeroDecimal = (text: string): string =>
  text.endsWith('.0') ? text.slice(0, -2) : text;

const isHttpUrl = (value: string): boolean => {
  try {
    const parsed = new URL(value);
    return parsed.protocol === 'http:' || parsed.protocol === 'https:';
  } catch {
    return false;
  }
};

/** Whether the spec points at a non-GitHub git source instead of npm/GitHub shorthand. */
const isNonGithubGitSpec = (spec: string): boolean => {
  const value = trimmed(spec).toLowerCase();
  return value.startsWith('gitlab:')
    || value.startsWith('bitbucket:')
    || value.startsWith('git+')
    || value.startsWith('git://')
    || value.startsWith('https://')
    || value.startsWith('http://');
};

/** Whether a GitHub spec selects a monorepo subdirectory (`#ref:subdir` / `#:subdir`). */
const githubSpecHasSubdir = (spec: string): boolean => {
  const value = trimmed(spec).toLowerCase();
  if (!value.startsWith('github:')) {
    return false;
  }
  const hashIndex = value.indexOf('#');
  return hashIndex !== -1 && value.slice(hashIndex + 1).includes(':');
};

/** Install spec handed to `installPlugin`; falls back to the npm package. */
export const getMarketInstallSpec = (listing: MarketPluginListing): string =>
  trimmed(listing.installSpec) || listing.package;

/** Stable identity for React keys, detail selection and installing state. */
export const getMarketListingKey = (listing: MarketPluginListing): string =>
  trimmed(listing.installSpec) || listing.package;

/** Whether the install spec points straight at a GitHub repository (ASCII case-insensitive). */
export const isGithubInstallSpec = (spec: string | null | undefined): boolean =>
  trimmed(spec).toLowerCase().startsWith('github:');

/**
 * Official plugins (built-in agents and `builtin:<id>` packages shipped in the
 * app) have no registry page and no install command.
 */
export const isBuiltinMarketListing = (
  listing: Pick<MarketPluginListing, 'package' | 'installSpec' | 'builtinAgentId'>,
): boolean =>
  trimmed(listing.package).startsWith('builtin:')
  || trimmed(listing.installSpec).startsWith('builtin:')
  || Boolean(listing.builtinAgentId);

/**
 * Compact popularity number: 999, 1.2k, 12.3k, 104k, 1.2M.
 * Non-finite and negative inputs collapse to "0".
 */
export const formatCompactCount = (value: number): string => {
  if (!Number.isFinite(value) || value < 0) {
    return '0';
  }
  if (value < 1_000) {
    const rounded = Math.round(value);
    // Values in [999.5, 1000) round up to a whole thousand.
    if (rounded < 1_000) {
      return String(rounded);
    }
    return '1k';
  }
  if (value < 1_000_000) {
    const thousands = value / 1_000;
    if (thousands >= 100) {
      const rounded = Math.round(thousands);
      // 999,500–999,999 rounds up to 1000k; promote to millions instead.
      if (rounded >= 1_000) {
        return `${trimZeroDecimal((value / 1_000_000).toFixed(1))}M`;
      }
      return `${rounded}k`;
    }
    return `${trimZeroDecimal(thousands.toFixed(1))}k`;
  }
  const millions = value / 1_000_000;
  return `${trimZeroDecimal(millions.toFixed(1))}M`;
};

/**
 * External link for a listing: its GitHub repository when it installs from
 * GitHub (or is an unreviewed repo with a repository URL), else its npm page.
 * Official built-in plugins have no registry page. Non-GitHub git sources and
 * package-less listings (self-hosted Gitea / GitLab / Bitbucket repositories)
 * link to their browser-openable `http(s)://` repository URL, rendered with the
 * existing GitHub link kind.
 */
export const resolveMarketExternalLink = (
  listing: MarketPluginListing,
): MarketExternalLink | null => {
  if (isBuiltinMarketListing(listing)) {
    return null;
  }
  const installSpec = trimmed(listing.installSpec);
  const repository = trimmed(listing.repository);
  const webRepository = isHttpUrl(repository) ? repository : '';
  if (isGithubInstallSpec(installSpec)) {
    const url = webRepository || githubRepositoryFromSpec(installSpec);
    if (url) {
      return { kind: 'github', url };
    }
  }
  if (
    webRepository
    && (listing.unverified || isNonGithubGitSpec(installSpec) || !trimmed(listing.package))
  ) {
    return { kind: 'github', url: webRepository };
  }
  const packageName = trimmed(listing.package);
  if (packageName) {
    return { kind: 'npm', url: `https://www.npmjs.com/package/${packageName}` };
  }
  return null;
};

/** Reference install command shown in the market detail modal. */
export const resolveMarketInstallCommand = (
  listing: MarketPluginListing,
): string | null => {
  if (isBuiltinMarketListing(listing)) {
    return null;
  }
  const installSpec = trimmed(listing.installSpec);
  if (isGithubInstallSpec(installSpec)) {
    // Bun cannot install a monorepo subdirectory, so point those readers at the
    // app CLI (which understands `#ref:subdir`) instead of a misleading command.
    return githubSpecHasSubdir(installSpec)
      ? `aitoolbox plugin install ${installSpec}`
      : `bun add ${installSpec}`;
  }
  if (isNonGithubGitSpec(installSpec)) {
    return `aitoolbox plugin install ${installSpec}`;
  }
  const packageName = trimmed(listing.package);
  return packageName ? `npm install ${packageName}` : null;
};
