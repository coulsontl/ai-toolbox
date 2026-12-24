/**
 * Pure helpers that let the installed plugins list reuse the market detail
 * card: resolve the display name the market index knows, and turn an installed
 * record into an equivalent `MarketPluginListing` when the market has no
 * matching entry (local directories, built-in agents).
 *
 * The view owns fetching; everything here is a deterministic transform so the
 * name priority and the listing projection can be unit tested without React
 * or Tauri.
 */

import type {
  InstalledPluginRecord,
  MarketPluginListing,
} from '../../../../services/pluginsApi';

export interface InstalledPluginListingOptions {
  /** Description used when the installed record has no market listing. */
  description: string;
  /** Latest version already detected by update checks; beats listing/record versions. */
  latestVersion?: string | null;
}

const trimmed = (value: string | null | undefined): string => (value ?? '').trim();

const hasNonEmptySummary = (
  summary: Record<string, string> | null | undefined,
): boolean => (summary
  ? Object.values(summary).some((value) => trimmed(value).length > 0)
  : false);

/**
 * Explicit human-readable name first (the plugin's own `magpie.name`, e.g.
 * "AnyRouter"), then the market index name (e.g. "Qoder" for packages that
 * only name themselves in the market), then display name, package name and id.
 *
 * A display name that merely repeats the package name carries no human-facing
 * meaning, so it does not block the market name.
 */
export const resolveInstalledPluginName = (
  plugin: InstalledPluginRecord,
  listing?: MarketPluginListing | null,
): string => {
  const displayName = trimmed(plugin.displayName);
  const packageName = trimmed(plugin.packageName);
  if (displayName && displayName !== packageName) {
    return displayName;
  }
  const marketName = trimmed(listing?.name);
  if (marketName) {
    return marketName;
  }
  if (displayName) {
    return displayName;
  }
  if (packageName) {
    return packageName;
  }
  return plugin.id;
};

/**
 * Local directories, built-in plugins and generic git sources have no npm
 * registry package: the installed detail card must not synthesize npm links
 * or `npm install` commands for them.
 */
export const hasRegistryPackage = (sourceType: string): boolean =>
  sourceType === 'npm' || sourceType === 'github';

const stripPrefixIgnoreCase = (value: string, prefix: string): string | null =>
  (value.slice(0, prefix.length).toLowerCase() === prefix
    ? value.slice(prefix.length)
    : null);

interface GitSpecParts {
  path: string;
  ref: string;
  subdir: string;
}

/** Split an `owner/repo[#ref[:subdir]]` tail into repository path, ref and subdir. */
const parseGitSpecTail = (tail: string): GitSpecParts | null => {
  const value = tail.trim();
  if (!value) {
    return null;
  }
  const hashIndex = value.indexOf('#');
  const rawPath = hashIndex === -1 ? value : value.slice(0, hashIndex);
  const fragment = hashIndex === -1 ? '' : value.slice(hashIndex + 1);
  const repoPath = rawPath.replace(/^\/+|\/+$/g, '');
  if (!repoPath) {
    return null;
  }
  const colonIndex = fragment.indexOf(':');
  const ref = (colonIndex === -1 ? fragment : fragment.slice(0, colonIndex)).trim();
  const subdir = (colonIndex === -1 ? '' : fragment.slice(colonIndex + 1))
    .trim()
    .replace(/^\/+|\/+$/g, '');
  return { path: repoPath, ref, subdir };
};

export const githubRepositoryFromSpec = (spec: string): string | null => {
  const tail = stripPrefixIgnoreCase(trimmed(spec), 'github:');
  if (tail === null) {
    return null;
  }
  const parts = parseGitSpecTail(tail);
  if (!parts) {
    return null;
  }
  const base = `https://github.com/${parts.path}`;
  if (parts.ref && parts.subdir) {
    return `${base}/tree/${parts.ref}/${parts.subdir}`;
  }
  if (parts.ref) {
    return `${base}/tree/${parts.ref}`;
  }
  if (parts.subdir) {
    return `${base}/tree/HEAD/${parts.subdir}`;
  }
  return base;
};

/** Strip scheme wrappers, fragments and `.git` from a browser-openable Git URL. */
const webRepositoryUrlFromSpec = (spec: string): string | null => {
  const value = trimmed(spec);
  const lower = value.toLowerCase();
  let url: string | null = null;
  if (lower.startsWith('git+https://') || lower.startsWith('git+http://')) {
    url = value.slice('git+'.length);
  } else if (lower.startsWith('https://') || lower.startsWith('http://')) {
    url = value;
  }
  if (!url) {
    return null;
  }
  const withoutFragment = url.split('#', 1)[0];
  const cleaned = withoutFragment
    .replace(/\/+$/, '')
    .replace(/\.git$/i, '')
    .replace(/\/+$/, '');
  const afterScheme = cleaned.replace(/^https?:\/\//i, '');
  const pathStart = afterScheme.indexOf('/');
  if (pathStart <= 0 || pathStart === afterScheme.length - 1) {
    return null;
  }
  return cleaned;
};

/**
 * Repository URL for a `sourceType === 'git'` record. GitHub shorthand follows
 * the same monorepo-aware mapping as GitHub installs; GitLab and Bitbucket
 * specs resolve to their hosted repository page (GitLab appends `/-/tree/...`
 * when a subdirectory was selected), and web-openable Git URLs drop their
 * `git+` wrapper, fragment and `.git` suffix. `git+ssh://` / `git://` URLs
 * cannot be opened in a browser and yield `null`.
 */
export const gitRepositoryFromSpec = (spec: string): string | null => {
  const value = trimmed(spec);
  if (!value) {
    return null;
  }
  if (stripPrefixIgnoreCase(value, 'github:') !== null) {
    return githubRepositoryFromSpec(value);
  }
  const gitlabTail = stripPrefixIgnoreCase(value, 'gitlab:');
  if (gitlabTail !== null) {
    const parts = parseGitSpecTail(gitlabTail);
    if (!parts) {
      return null;
    }
    const base = `https://gitlab.com/${parts.path}`;
    if (parts.subdir) {
      return `${base}/-/tree/${parts.ref || 'HEAD'}/${parts.subdir}`;
    }
    return base;
  }
  const bitbucketTail = stripPrefixIgnoreCase(value, 'bitbucket:');
  if (bitbucketTail !== null) {
    const parts = parseGitSpecTail(bitbucketTail);
    return parts ? `https://bitbucket.org/${parts.path}` : null;
  }
  return webRepositoryUrlFromSpec(value);
};

/**
 * Project an installed record onto the market detail card's input shape.
 *
 * A matching market listing is shallow-copied with `installed` forced to true,
 * so a stale market cache never renders an install button for something that
 * is already installed. Its name, icon, providers, summary and versions are
 * merged so empty or stale market cache fields fall back to the installed
 * record and a freshly detected update version wins over cached ones. Without
 * a listing the record itself supplies the card data; only registry-backed
 * sources keep their package name, keeping npm links and install commands away
 * from local and built-in plugins. GitHub installs keep their `github:` spec
 * and repository URL so the detail card offers the right external link and
 * install command; generic `git` installs keep their spec and browser-openable
 * repository URL the same way.
 */
export const resolveInstalledPluginListing = (
  plugin: InstalledPluginRecord,
  listing: MarketPluginListing | null | undefined,
  options: InstalledPluginListingOptions,
): MarketPluginListing => {
  const latestVersion = trimmed(options.latestVersion) || plugin.version || null;
  if (listing) {
    return {
      ...listing,
      name: resolveInstalledPluginName(plugin, listing),
      icon: trimmed(listing.icon) ? listing.icon : plugin.icon,
      providers: (listing.providers?.length ?? 0) > 0 ? listing.providers : plugin.providers,
      summary: hasNonEmptySummary(listing.summary) ? listing.summary : plugin.summary,
      installed: true,
      installedVersion: plugin.version || listing.installedVersion || null,
      latestVersion: trimmed(options.latestVersion) || listing.latestVersion || null,
    };
  }

  const githubSource = plugin.sourceType === 'github';
  const gitSource = plugin.sourceType === 'git';
  const repository = githubSource
    ? githubRepositoryFromSpec(plugin.spec)
    : gitSource
      ? gitRepositoryFromSpec(plugin.spec)
      : null;
  return {
    package: hasRegistryPackage(plugin.sourceType) ? plugin.packageName : '',
    installSpec: githubSource || gitSource ? trimmed(plugin.spec) || null : null,
    name: resolveInstalledPluginName(plugin, null),
    icon: plugin.icon,
    providers: plugin.providers,
    community: false,
    kind: plugin.kind,
    summary: plugin.summary,
    marketIds: plugin.marketId ? [plugin.marketId] : [],
    installed: true,
    installedVersion: plugin.version || null,
    latestVersion,
    description: options.description,
    repository,
    homepage: null,
    license: null,
    npmPublished: null,
    distPublished: null,
    // Installed built-in agents keep the bare manifest id as `packageName`;
    // the market listing identifies them by that same id. Official plugins
    // such as `builtin:search-x` are regular installed records, not agents.
    builtinAgentId:
      plugin.sourceType === 'builtin' && plugin.kind === 'agent'
        ? plugin.packageName || null
        : null,
  };
};
