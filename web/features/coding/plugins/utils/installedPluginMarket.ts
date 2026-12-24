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
 * is already installed. Its name, icon, providers, summary and versions are
 * merged so empty or stale market cache fields fall back to the installed
 * record and a freshly detected update version wins over cached ones. Without
 * a listing the record itself supplies the card data; only registry-backed
 * sources keep their package name, keeping npm links and install commands away
 * from local and built-in plugins. GitHub installs keep their `github:` spec
 * and repository URL so the detail card offers the right external link and
 * install command.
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
    latestVersion,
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
