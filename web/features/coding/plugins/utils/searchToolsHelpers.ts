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
  PluginSearchConfig,
  PluginSearchMode,
  PluginSearchSourceConfig,
  PluginSearchSourceView,
} from '../../../../services/pluginsApi';
import {
  buildColumnWidthSpecs,
  buildResizableGridLayout,
  type ColumnWidthsMap,
  type ResizableGridColumnDef,
} from '../../../../components/common/TableColumnResize/columnWidths';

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

/**
 * Whether a source truly takes no API key (`noKey`). The UI hides key and
 * URL inputs for these sources and shows a compact keyless badge instead.
 */
export const sourceIsKeyless = (
  source: Pick<PluginSearchSourceView, 'noKey'>,
): boolean => source.noKey === true;

/**
 * Whether a source is ready without any API key: `noKey` shares
 * `keyOptional`'s ready-without-a-key semantics in the backend.
 */
export const sourceReadyWithoutKey = (
  source: Pick<PluginSearchSourceView, 'keyOptional' | 'noKey'>,
): boolean => source.noKey === true || source.keyOptional === true;

/** Whether the UI should ask the user for an API key for this source. */
export const sourceNeedsKey = (
  source: Pick<PluginSearchSourceView, 'keyOptional' | 'noKey'>,
): boolean => !sourceReadyWithoutKey(source);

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

/** One editable source row (discovered view + current draft config). */
export interface SearchRoutingSourceRow {
  view: PluginSearchSourceView;
  config: PluginSearchSourceConfig;
}

/** Routing fields of the draft config that affect the live preview. */
export type SearchRoutingDraft = Pick<
  PluginSearchConfig,
  'defaultMode' | 'fastTimeoutSecs' | 'fetchOrder'
>;

export interface SearchRoutingSearchSource {
  sourceKey: string;
  name: string;
  effectiveTimeoutSecs: number;
}

export interface SearchRoutingModePreview {
  mode: PluginSearchMode;
  strategy: 'serial' | 'parallel';
  isDefault: boolean;
  timeoutCapSecs: number | null;
  primary: SearchRoutingSearchSource[];
  fallback: SearchRoutingSearchSource[];
}

export interface SearchRoutingFetchSource {
  sourceKey: string;
  name: string;
  readPriority: boolean;
  timeoutSecs: number;
}

export interface SearchRoutingPreview {
  searchModes: SearchRoutingModePreview[];
  fetch: SearchRoutingFetchSource[];
}

const ROUTING_SEARCH_MODES: readonly PluginSearchMode[] = ['fast', 'balanced', 'full'];

const sortRowsByOrder = <T extends { config: PluginSearchSourceConfig }>(
  rows: readonly T[],
): T[] => [...rows].sort((left, right) => left.config.order - right.config.order);

const effectiveSearchTimeoutSecs = (
  timeoutSecs: number,
  mode: PluginSearchMode,
  fastTimeoutCapSecs: number,
): number => {
  const normalized = Math.max(1, timeoutSecs);
  return mode === 'fast' ? Math.min(normalized, fastTimeoutCapSecs) : normalized;
};

const buildModePreview = (
  sourceRows: readonly SearchRoutingSourceRow[],
  draft: SearchRoutingDraft,
  mode: PluginSearchMode,
): SearchRoutingModePreview => {
  const fastTimeoutCapSecs = Math.max(1, draft.fastTimeoutSecs);
  const participating = sourceRows.filter(
    (row) => row.config.enabled
      && sourceCanSearch(row.view)
      && row.config.modes.includes(mode),
  );
  const toPreviewSource = (row: SearchRoutingSourceRow): SearchRoutingSearchSource => ({
    sourceKey: row.view.sourceKey,
    name: row.view.name,
    effectiveTimeoutSecs: effectiveSearchTimeoutSecs(
      row.config.timeoutSecs,
      mode,
      fastTimeoutCapSecs,
    ),
  });
  return {
    mode,
    strategy: mode === 'fast' ? 'serial' : 'parallel',
    isDefault: draft.defaultMode === mode,
    timeoutCapSecs: mode === 'fast' ? fastTimeoutCapSecs : null,
    primary: sortRowsByOrder(participating.filter((row) => !row.config.fallbackOnly))
      .map(toPreviewSource),
    fallback: sortRowsByOrder(participating.filter((row) => row.config.fallbackOnly))
      .map(toPreviewSource),
  };
};

/**
 * Mirrors `router.rs::fetch_candidates`: unlisted `readPriority` readers go
 * first (by `order`), then the explicitly configured `fetchOrder` entries
 * (matched by `sourceKey` or `searchId`, deduped), then the remaining ordinary
 * readers (by `order`).
 */
const buildFetchPreview = (
  sourceRows: readonly SearchRoutingSourceRow[],
  fetchOrder: readonly string[],
): SearchRoutingFetchSource[] => {
  const enabledReaders = sourceRows.filter(
    (row) => row.config.enabled && sourceCanFetch(row.view),
  );
  const configured: SearchRoutingSourceRow[] = [];
  const seenKeys = new Set<string>();
  for (const rawName of fetchOrder) {
    const name = rawName.trim();
    if (!name) {
      continue;
    }
    const matched = enabledReaders.find(
      (row) => row.view.sourceKey === name || row.view.searchId === name,
    );
    if (!matched || seenKeys.has(matched.view.sourceKey)) {
      continue;
    }
    seenKeys.add(matched.view.sourceKey);
    configured.push(matched);
  }
  const unlisted = enabledReaders.filter((row) => !seenKeys.has(row.view.sourceKey));
  const unlistedPriority = sortRowsByOrder(
    unlisted.filter((row) => row.view.readPriority === true),
  );
  const unlistedOrdinary = sortRowsByOrder(
    unlisted.filter((row) => row.view.readPriority !== true),
  );
  return [...unlistedPriority, ...configured, ...unlistedOrdinary].map((row) => ({
    sourceKey: row.view.sourceKey,
    name: row.view.name,
    readPriority: row.view.readPriority === true,
    timeoutSecs: Math.max(1, row.config.timeoutSecs),
  }));
};

/**
 * Live routing preview for the Tools Center web-search tab. Pure mirror of the
 * backend router (`router.rs`) for `web_search` (fast / balanced / full) and
 * `web_fetch` (default fetch order, no explicit channels).
 */
export const buildSearchRoutingPreview = (
  sourceRows: readonly SearchRoutingSourceRow[],
  draft: SearchRoutingDraft,
): SearchRoutingPreview => ({
  searchModes: ROUTING_SEARCH_MODES.map((mode) => buildModePreview(sourceRows, draft, mode)),
  fetch: buildFetchPreview(sourceRows, draft.fetchOrder),
});

/** Column keys of the Tools Center search-source table. */
export type SearchSourcesTableColumnKey =
  | 'source'
  | 'capabilities'
  | 'modes'
  | 'fallbackOnly'
  | 'order'
  | 'timeout'
  | 'enabled'
  | 'actions';

/** Column keys of the Tools Center plugin MCP tools table. */
export type McpToolsTableColumnKey = 'tool' | 'plugin' | 'description' | 'tags';

export const SEARCH_SOURCES_TABLE_COLUMN_DEFS: readonly ResizableGridColumnDef<SearchSourcesTableColumnKey>[] = [
  { key: 'source', track: 'minmax(200px, 1.6fr)', minWidth: 100, defaultMinWidth: 200 },
  { key: 'capabilities', track: '108px', minWidth: 56, defaultMinWidth: 108 },
  { key: 'modes', track: '168px', minWidth: 72, defaultMinWidth: 168 },
  { key: 'fallbackOnly', track: '72px', minWidth: 46, defaultMinWidth: 72 },
  { key: 'order', track: '72px', minWidth: 52, defaultMinWidth: 72 },
  { key: 'timeout', track: '88px', minWidth: 60, defaultMinWidth: 88 },
  { key: 'enabled', track: '60px', minWidth: 44, defaultMinWidth: 60 },
  { key: 'actions', track: '84px', minWidth: 52, defaultMinWidth: 84 },
];

export const MCP_TOOLS_TABLE_COLUMN_DEFS: readonly ResizableGridColumnDef<McpToolsTableColumnKey>[] = [
  { key: 'tool', track: 'minmax(190px, 1.15fr)', minWidth: 96, defaultMinWidth: 190 },
  { key: 'plugin', track: 'minmax(140px, 0.9fr)', minWidth: 80, defaultMinWidth: 140 },
  { key: 'description', track: 'minmax(220px, 1.7fr)', minWidth: 100, defaultMinWidth: 220 },
  { key: 'tags', track: '128px', minWidth: 64, defaultMinWidth: 128 },
];

export const SEARCH_SOURCES_TABLE_COLUMN_SPECS = buildColumnWidthSpecs(
  SEARCH_SOURCES_TABLE_COLUMN_DEFS,
);

export const MCP_TOOLS_TABLE_COLUMN_SPECS = buildColumnWidthSpecs(MCP_TOOLS_TABLE_COLUMN_DEFS);

/** Grid template and minimum width of the Tools Center search-source table. */
export const buildSearchSourcesTableGridLayout = (
  columnWidths: ColumnWidthsMap<SearchSourcesTableColumnKey> = {},
): { gridTemplateColumns: string; minWidth: number } => buildResizableGridLayout({
  columns: SEARCH_SOURCES_TABLE_COLUMN_DEFS,
  widths: columnWidths,
  gap: 10,
  horizontalPadding: 24,
});

/** Grid template and minimum width of the Tools Center plugin MCP tools table. */
export const buildMcpToolsTableGridLayout = (
  columnWidths: ColumnWidthsMap<McpToolsTableColumnKey> = {},
): { gridTemplateColumns: string; minWidth: number } => buildResizableGridLayout({
  columns: MCP_TOOLS_TABLE_COLUMN_DEFS,
  widths: columnWidths,
  gap: 10,
  horizontalPadding: 24,
});
