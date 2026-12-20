/**
 * Pure helpers for the Tools Center web-search tab: built-in SearchX install
 * detection, source capability flags, channel option filtering and the smart
 * config action of a source row.
 *
 * Zero React, Tauri or alias imports so the module loads directly in Node
 * tests via `--experimental-strip-types`.
 */

import type {
  InstalledPluginRecord,
  PluginSearchSourceView,
} from '../../../../services/pluginsApi';

/** Installed record id and market spec of the official built-in SearchX. */
export const BUILTIN_SEARCH_X_SPEC = 'builtin:search-x';

/** Page id of the built-in SearchX graphical config page. */
export const BUILTIN_SEARCH_X_CONFIG_PAGE_ID = 'config';

export type SearchSourceCapability = 'search' | 'read' | 'readPriority';

export type SourceConfigTarget =
  | { kind: 'page'; pluginId: string; pageId: string }
  | { kind: 'options'; pluginId: string }
  | { kind: 'unavailable' };

/** Whether an installed record is the built-in SearchX plugin. */
export const isBuiltinSearchXPlugin = (
  plugin: Pick<InstalledPluginRecord, 'id' | 'spec'>,
): boolean => plugin.id === BUILTIN_SEARCH_X_SPEC || plugin.spec === BUILTIN_SEARCH_X_SPEC;

/** Whether the installed list already contains the built-in SearchX plugin. */
export const hasInstalledSearchX = (
  plugins: readonly Pick<InstalledPluginRecord, 'id' | 'spec'>[],
): boolean => plugins.some(isBuiltinSearchXPlugin);

/** Resolve the installed record behind one search source row. */
export const findInstalledPluginForSource = (
  pluginId: string,
  plugins: readonly InstalledPluginRecord[],
): InstalledPluginRecord | undefined =>
  plugins.find((plugin) => plugin.id === pluginId)
  ?? plugins.find((plugin) => plugin.spec === pluginId);

/**
 * Pick the config surface of a source row's plugin: a plugin page when the
 * package declares one (graphical config), otherwise the JSON options modal.
 */
export const resolveSourceConfigTarget = (
  plugin: Pick<InstalledPluginRecord, 'id' | 'pages'> | undefined,
): SourceConfigTarget => {
  if (!plugin) {
    return { kind: 'unavailable' };
  }
  const firstPage = plugin.pages?.[0];
  if (firstPage) {
    return { kind: 'page', pluginId: plugin.id, pageId: firstPage.id };
  }
  return { kind: 'options', pluginId: plugin.id };
};

/** Older hosts omit `searches`; only an explicit `false` disables search. */
export const sourceCanSearch = (source: Pick<PluginSearchSourceView, 'searches'>): boolean =>
  source.searches !== false;

/** Whether a source can read/fetch pages (`reads`). */
export const sourceCanFetch = (source: Pick<PluginSearchSourceView, 'reads'>): boolean =>
  source.reads;

/** Capability badges shown for one source row, in display order. */
export const getSourceCapabilities = (
  source: Pick<PluginSearchSourceView, 'searches' | 'reads' | 'readPriority'>,
): SearchSourceCapability[] => {
  const capabilities: SearchSourceCapability[] = [];
  if (sourceCanSearch(source)) {
    capabilities.push('search');
  }
  if (sourceCanFetch(source)) {
    capabilities.push('read');
  }
  if (source.readPriority === true) {
    capabilities.push('readPriority');
  }
  return capabilities;
};

/** Whether any listed source can take part in web search. */
export const hasSearchableSource = (
  sources: readonly Pick<PluginSearchSourceView, 'searches'>[],
): boolean => sources.some(sourceCanSearch);

/**
 * Show the SearchX setup guide when the plugin is installed but no source can
 * search yet (for example only the default read-only GitHub source exists).
 */
export const shouldShowSearchXGuide = (
  plugins: readonly Pick<InstalledPluginRecord, 'id' | 'spec'>[],
  sources: readonly Pick<PluginSearchSourceView, 'searches'>[],
): boolean => hasInstalledSearchX(plugins) && !hasSearchableSource(sources);

/**
 * Channel dropdown options for the test drawer. Search mode only offers
 * searchable sources; fetch mode only offers sources that can read pages.
 */
export const filterSourceOptions = (
  sources: readonly PluginSearchSourceView[],
  mode: 'search' | 'fetch',
): Array<{ value: string; label: string }> =>
  sources
    .filter((source) => (mode === 'search' ? sourceCanSearch(source) : sourceCanFetch(source)))
    .map((source) => ({
      value: source.sourceKey,
      label: `${source.name} (${source.sourceKey})`,
    }));
