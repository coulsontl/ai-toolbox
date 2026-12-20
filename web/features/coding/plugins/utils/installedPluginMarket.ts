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
}

const trimmed = (value: string | null | undefined): string => (value ?? '').trim();

/**
 * Market name, installed display name, package name, then the internal id.
 * The installed record often leaves `displayName` empty, while the market
 * index carries the human-facing name (e.g. "Qoder").
 */
export const resolveInstalledPluginName = (
  plugin: InstalledPluginRecord,
  listing?: MarketPluginListing | null,
): string => {
  const marketName = trimmed(listing?.name);
  if (marketName) {
    return marketName;
  }
  const displayName = trimmed(plugin.displayName);
  if (displayName) {
    return displayName;
  }
  if (plugin.packageName) {
    return plugin.packageName;
  }
  return plugin.id;
};

/** Local directories and built-in agents have no registry package to install. */
const hasRegistryPackage = (sourceType: string): boolean =>
  sourceType === 'npm' || sourceType === 'github';

const githubRepositoryFromSpec = (spec: string): string | null => {
  const value = trimmed(spec);
  if (!value.startsWith('github:')) {
    return null;
  }
  const repoPath = value.slice('github:'.length).trim();
  return repoPath ? `https://github.com/${repoPath}` : null;
};

/**
 * Project an installed record onto the market detail card's input shape.
 *
 * A matching market listing is shallow-copied with `installed` forced to true,
 * so a stale market cache never renders an install button for something that
 * is already installed. Without a listing the record itself supplies the card
 * data; only registry-backed sources keep their package name, keeping npm
 * links and install commands away from local and built-in plugins. GitHub
 * installs keep their `github:` spec and repository URL so the detail card
 * offers the right external link and install command.
 */
export const resolveInstalledPluginListing = (
  plugin: InstalledPluginRecord,
  listing: MarketPluginListing | null | undefined,
  options: InstalledPluginListingOptions,
): MarketPluginListing => {
  if (listing) {
    return {
      ...listing,
      installed: true,
      installedVersion: plugin.version || listing.installedVersion || null,
    };
  }

  const githubSource = plugin.sourceType === 'github';
  return {
    package: hasRegistryPackage(plugin.sourceType) ? plugin.packageName : '',
    installSpec: githubSource ? plugin.spec || null : null,
    name: resolveInstalledPluginName(plugin, null),
    icon: plugin.icon,
    providers: plugin.providers,
    community: false,
    kind: plugin.kind,
    summary: plugin.summary,
    marketIds: plugin.marketId ? [plugin.marketId] : [],
    installed: true,
    installedVersion: plugin.version || null,
    latestVersion: plugin.version || null,
    description: options.description,
    repository: githubSource ? githubRepositoryFromSpec(plugin.spec) : null,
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
