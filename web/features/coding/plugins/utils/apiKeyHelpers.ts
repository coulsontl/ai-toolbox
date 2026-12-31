/**
 * Pure helpers behind the plugin gateway API key workbench.
 *
 * Everything here is deterministic and dependency-free (type-only imports) so
 * it can be unit tested without React, Tauri or the Bun host.
 */

import type {
  PluginApiKeyAccessScope,
  PluginApiKeyView,
} from '@/services/pluginsApi';
import {
  buildColumnWidthSpecs,
  buildResizableGridLayout,
  type ColumnWidthsMap,
  type ResizableGridColumnDef,
} from '../../../../components/common/TableColumnResize/columnWidths';

/** Status segmented control value for the API key table. */
export type ApiKeyStatusFilter = 'all' | 'enabled' | 'disabled';

/** Column keys of the gateway API key table. */
export type ApiKeyTableColumnKey =
  | 'name'
  | 'key'
  | 'scope'
  | 'usage'
  | 'status'
  | 'lastUsed'
  | 'actions';

export const API_KEY_TABLE_COLUMN_DEFS: readonly ResizableGridColumnDef<ApiKeyTableColumnKey>[] = [
  { key: 'name', track: 'minmax(118px, 1.2fr)', minWidth: 72, defaultMinWidth: 118 },
  { key: 'key', track: 'minmax(180px, 1.5fr)', minWidth: 96, defaultMinWidth: 180 },
  { key: 'scope', track: 'minmax(140px, 1.25fr)', minWidth: 84, defaultMinWidth: 140 },
  { key: 'usage', track: 'minmax(100px, 1fr)', minWidth: 64, defaultMinWidth: 100 },
  { key: 'status', track: '100px', minWidth: 56, defaultMinWidth: 100 },
  { key: 'lastUsed', track: 'minmax(92px, 0.8fr)', minWidth: 60, defaultMinWidth: 92 },
  { key: 'actions', track: '96px', minWidth: 72, defaultMinWidth: 96 },
];

export const API_KEY_TABLE_COLUMN_SPECS = buildColumnWidthSpecs(API_KEY_TABLE_COLUMN_DEFS);

/** Grid template and minimum width of the API key table. */
export const buildApiKeyTableGridLayout = (
  columnWidths: ColumnWidthsMap<ApiKeyTableColumnKey> = {},
): { gridTemplateColumns: string; minWidth: number } => buildResizableGridLayout({
  columns: API_KEY_TABLE_COLUMN_DEFS,
  widths: columnWidths,
  gap: 8,
  horizontalPadding: 24,
});

/** Built-in MCP tools the gateway always exposes for web search / fetch. */
export const BUILTIN_SEARCH_MCP_TOOLS = ['web_search', 'web_fetch'] as const;

/** One selectable MCP tool in the API key editor and table filters. */
export interface ApiKeyToolOption {
  mcpName: string;
  /** Human-readable title; plugin tools fall back to their `mcpName`. */
  label: string;
  description: string;
  source: 'builtin-search' | 'plugin';
  pluginName?: string;
  available: boolean;
}

/** One resolved allowed-tool label, with its availability flag. */
export interface ApiKeyToolLabel {
  name: string;
  label: string;
  /** The tool is no longer exposed by the current gateway / plugin list. */
  missing: boolean;
}

/** Legacy-safe subset of an API key row used to resolve its access scopes. */
export interface ApiKeyAccessScopeSource {
  channelScope?: PluginApiKeyAccessScope;
  allowedChannelIds?: string[];
  toolScope?: PluginApiKeyAccessScope;
  allowedToolNames?: string[];
}

const isAccessScope = (value: unknown): value is PluginApiKeyAccessScope =>
  value === 'all' || value === 'selected' || value === 'none';

/**
 * Resolve the channel access scope, falling back for records created before
 * `channelScope` existed: an empty allowlist meant every channel.
 */
export const resolveEffectiveChannelScope = (
  item: Pick<ApiKeyAccessScopeSource, 'channelScope' | 'allowedChannelIds'>,
): PluginApiKeyAccessScope => {
  if (isAccessScope(item.channelScope)) {
    return item.channelScope;
  }
  const channelIds = item.allowedChannelIds ?? [];
  return channelIds.length === 0 ? 'all' : 'selected';
};

/**
 * Resolve the MCP tool access scope, falling back for legacy records: explicit
 * tool names mean `selected`; otherwise legacy keys inherited `all` from an
 * unrestricted channel scope and `none` once channels were restricted.
 */
export const resolveEffectiveToolScope = (
  item: Pick<
    ApiKeyAccessScopeSource,
    'channelScope' | 'allowedChannelIds' | 'toolScope' | 'allowedToolNames'
  >,
): PluginApiKeyAccessScope => {
  if (isAccessScope(item.toolScope)) {
    return item.toolScope;
  }
  const toolNames = item.allowedToolNames ?? [];
  if (toolNames.length > 0) {
    return 'selected';
  }
  return resolveEffectiveChannelScope(item) === 'all' ? 'all' : 'none';
};

/** Preset ids rendered in the editor's quick permission bar. */
export type ApiKeyPermissionPreset =
  | 'search_only'
  | 'full'
  | 'channels_only'
  | 'tools_only';

/** Detection result of the current form state against the presets. */
export type DetectedApiKeyPermissionPreset = ApiKeyPermissionPreset | 'custom';

/** Canonical scope + allowlist state written by a preset. */
export interface ApiKeyPermissionPresetState {
  channelScope: PluginApiKeyAccessScope;
  allowedChannelIds: string[];
  toolScope: PluginApiKeyAccessScope;
  allowedToolNames: string[];
}

const isBuiltinSearchToolSelection = (toolNames: string[]): boolean => {
  const unique = new Set(
    toolNames.map((name) => name.trim()).filter((name) => name.length > 0),
  );
  if (unique.size !== BUILTIN_SEARCH_MCP_TOOLS.length) {
    return false;
  }
  return BUILTIN_SEARCH_MCP_TOOLS.every((tool) => unique.has(tool));
};

/**
 * Detect whether the form state exactly matches one quick preset. Any stray
 * allowlist entry outside the preset keeps the state `custom`.
 */
export const detectApiKeyPermissionPreset = (
  channelScope: PluginApiKeyAccessScope,
  allowedChannelIds: string[],
  toolScope: PluginApiKeyAccessScope,
  allowedToolNames: string[],
): DetectedApiKeyPermissionPreset => {
  const hasChannelSelection = allowedChannelIds.length > 0;
  const hasToolSelection = allowedToolNames.length > 0;
  if (
    channelScope === 'all'
    && toolScope === 'all'
    && !hasChannelSelection
    && !hasToolSelection
  ) {
    return 'full';
  }
  if (
    channelScope === 'all'
    && toolScope === 'none'
    && !hasChannelSelection
    && !hasToolSelection
  ) {
    return 'channels_only';
  }
  if (
    channelScope === 'none'
    && toolScope === 'all'
    && !hasChannelSelection
    && !hasToolSelection
  ) {
    return 'tools_only';
  }
  if (
    channelScope === 'none'
    && toolScope === 'selected'
    && !hasChannelSelection
    && isBuiltinSearchToolSelection(allowedToolNames)
  ) {
    return 'search_only';
  }
  return 'custom';
};

/** Expand a preset into the canonical editor state. */
export const applyApiKeyPermissionPreset = (
  preset: ApiKeyPermissionPreset,
): ApiKeyPermissionPresetState => {
  switch (preset) {
    case 'search_only':
      return {
        channelScope: 'none',
        allowedChannelIds: [],
        toolScope: 'selected',
        allowedToolNames: [...BUILTIN_SEARCH_MCP_TOOLS],
      };
    case 'channels_only':
      return {
        channelScope: 'all',
        allowedChannelIds: [],
        toolScope: 'none',
        allowedToolNames: [],
      };
    case 'tools_only':
      return {
        channelScope: 'none',
        allowedChannelIds: [],
        toolScope: 'all',
        allowedToolNames: [],
      };
    case 'full':
    default:
      return {
        channelScope: 'all',
        allowedChannelIds: [],
        toolScope: 'all',
        allowedToolNames: [],
      };
  }
};

/** One resolved allowed-channel label, with its availability flag. */
export interface ApiKeyChannelLabel {
  id: string;
  label: string;
  /** The channel no longer exists in the current plugin/custom channel lists. */
  missing: boolean;
}

/**
 * Search by name, remark, masked preview, channel (id or display name) and MCP
 * tool (name, label, description or plugin name), then narrow by the enabled
 * switch.
 */
export const filterApiKeys = (
  items: PluginApiKeyView[],
  search: string,
  statusFilter: ApiKeyStatusFilter,
  channelNameById?: ReadonlyMap<string, string>,
  toolOptionByName?: ReadonlyMap<string, ApiKeyToolOption>,
): PluginApiKeyView[] => {
  const needle = search.trim().toLowerCase();
  return items.filter((item) => {
    if (statusFilter === 'enabled' && !item.enabled) {
      return false;
    }
    if (statusFilter === 'disabled' && item.enabled) {
      return false;
    }
    if (!needle) {
      return true;
    }
    const channelNames = channelNameById
      ? item.allowedChannelIds.map((id) => channelNameById.get(id) ?? '')
      : [];
    const allowedToolNames = item.allowedToolNames ?? [];
    const toolTerms = toolOptionByName
      ? allowedToolNames.flatMap((name) => {
        const option = toolOptionByName.get(name);
        if (!option) {
          return [name];
        }
        return [
          name,
          option.label,
          option.description,
          option.pluginName ?? '',
        ];
      })
      : allowedToolNames;
    const haystack = [
      item.name,
      item.remark,
      item.keyPreview,
      item.keyPrefix,
      item.keyLast4,
      ...item.allowedChannelIds,
      ...channelNames,
      ...allowedToolNames,
      ...toolTerms,
      ...item.allowedIps,
    ].join(' ').toLowerCase();
    return haystack.includes(needle);
  });
};

/**
 * Split one allowlist textarea into entries. Newlines, ASCII/Chinese commas and
 * semicolons all separate entries; blanks are dropped and duplicates removed
 * while keeping the first-seen order.
 */
export const parseAllowedIpsInput = (raw: string): string[] => {
  const seen = new Set<string>();
  const entries: string[] = [];
  for (const part of raw.split(/[\n\r,，;；]+/)) {
    const entry = part.trim();
    if (!entry || seen.has(entry)) {
      continue;
    }
    seen.add(entry);
    entries.push(entry);
  }
  return entries;
};

/** One entry per line, for the allowlist textareas. */
export const formatAllowedIpsInput = (ips: string[]): string => ips.join('\n');

/** Per-address LAN endpoints derived from the gateway port. */
export interface LanModelRouterEndpoints {
  /** LAN IP reported by the backend. */
  address: string;
  /** OpenAI-compatible `/v1` endpoint. */
  openai: string;
  /** Anthropic root endpoint. */
  anthropic: string;
  /** Gemini `/v1beta` endpoint. */
  gemini: string;
}

/**
 * Build the three client endpoints for every LAN address. Blank and duplicate
 * addresses are dropped; an unusable port yields no endpoints. With
 * `rootCompatEnabled` the endpoints sit directly on the host root instead of
 * `/plugin/model-router`.
 */
export const deriveLanModelRouterEndpoints = (
  lanAddresses: string[],
  port: number,
  rootCompatEnabled = false,
): LanModelRouterEndpoints[] => {
  if (!Number.isFinite(port) || port <= 0) {
    return [];
  }
  const seen = new Set<string>();
  const endpoints: LanModelRouterEndpoints[] = [];
  for (const raw of lanAddresses) {
    const address = raw.trim();
    if (!address || seen.has(address)) {
      continue;
    }
    seen.add(address);
    const base = rootCompatEnabled
      ? `http://${address}:${port}`
      : `http://${address}:${port}/plugin/model-router`;
    endpoints.push({
      address,
      openai: `${base}/v1`,
      anthropic: base,
      gemini: `${base}/v1beta`,
    });
  }
  return endpoints;
};

const normalizePublicBaseUrl = (publicUrl?: string | null): string =>
  (publicUrl ?? '').trim().replace(/\/+$/, '');

const resolveDialableOrigin = (endpointUrl: string | null | undefined): string => {
  const trimmed = (endpointUrl ?? '').trim();
  if (!trimmed) {
    return '';
  }
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      return '';
    }
    const rawHost = parsed.hostname;
    const host = rawHost === '0.0.0.0' || rawHost === '[::]' || rawHost === '::'
      ? '127.0.0.1'
      : rawHost;
    return `${parsed.protocol}//${host}${parsed.port ? `:${parsed.port}` : ''}`;
  } catch {
    return '';
  }
};

/**
 * Derive the `/mcp/plugins` endpoint clients should call. A configured public
 * URL (headless / reverse-proxy deployments) wins; otherwise use the gateway
 * origin behind the model router endpoint, then the gateway listen port. With
 * `rootCompatEnabled` the short `/mcp` endpoint is returned instead.
 */
export const derivePluginToolsMcpEndpoint = (
  modelRouterEndpointUrl: string | null | undefined,
  publicUrl: string | null | undefined,
  listenPort: number,
  rootCompatEnabled = false,
): string | null => {
  const mcpPath = rootCompatEnabled ? '/mcp' : '/mcp/plugins';
  const publicBase = normalizePublicBaseUrl(publicUrl);
  if (publicBase) {
    return `${publicBase}${mcpPath}`;
  }
  const origin = resolveDialableOrigin(modelRouterEndpointUrl);
  if (origin) {
    return `${origin}${mcpPath}`;
  }
  if (Number.isFinite(listenPort) && listenPort > 0) {
    return `http://127.0.0.1:${listenPort}${mcpPath}`;
  }
  return null;
};

const trimTrailingZero = (value: string): string => value.replace(/\.0$/, '');

/** `999`, `12.3K`, `1.5M`, `2B`: compact token counters for dense table cells. */
export const formatCompactTokenCount = (value: number | null | undefined): string => {
  if (value == null || !Number.isFinite(value)) {
    return '—';
  }
  const absolute = Math.abs(value);
  if (absolute >= 1_000_000_000) {
    return `${trimTrailingZero((value / 1_000_000_000).toFixed(1))}B`;
  }
  if (absolute >= 1_000_000) {
    return `${trimTrailingZero((value / 1_000_000).toFixed(1))}M`;
  }
  if (absolute >= 1_000) {
    return `${trimTrailingZero((value / 1_000).toFixed(1))}K`;
  }
  return String(Math.trunc(value));
};

/**
 * USD cost from the backend's decimal string. Small estimates keep more
 * decimals so cheap usage never collapses into `$0.00`.
 */
export const formatUsdCost = (cost: string | number | null | undefined): string => {
  const parsed = typeof cost === 'number' ? cost : Number.parseFloat(cost ?? '');
  if (!Number.isFinite(parsed) || parsed === 0) {
    return '$0.00';
  }
  const absolute = Math.abs(parsed);
  const digits = absolute >= 1 ? 2 : absolute >= 0.01 ? 3 : 6;
  return `$${parsed.toFixed(digits)}`;
};

/** `90.0%`; an empty total reads as an em dash instead of a misleading 0%. */
export const formatSuccessRate = (success: number, total: number): string => {
  if (!Number.isFinite(success) || !Number.isFinite(total) || total <= 0) {
    return '—';
  }
  return `${((success / total) * 100).toFixed(1)}%`;
};

/** `25.0%`; an empty total reads as an em dash. */
export const formatUsagePercent = (part: number, total: number): string => {
  if (!Number.isFinite(part) || !Number.isFinite(total) || total <= 0) {
    return '—';
  }
  return `${((part / total) * 100).toFixed(1)}%`;
};

/**
 * Resolve allowed channel ids to display labels. An empty list means "every
 * channel"; missing channels keep their original id so old keys stay readable.
 */
export const resolveApiKeyChannelLabels = (
  allowedChannelIds: string[],
  channelNameById: ReadonlyMap<string, string>,
): ApiKeyChannelLabel[] => {
  const seen = new Set<string>();
  const labels: ApiKeyChannelLabel[] = [];
  for (const rawId of allowedChannelIds) {
    const id = rawId.trim();
    if (!id || seen.has(id)) {
      continue;
    }
    seen.add(id);
    const name = channelNameById.get(id)?.trim();
    labels.push(name
      ? { id, label: name, missing: false }
      : { id, label: id, missing: true });
  }
  return labels;
};

/**
 * Resolve allowed MCP tool names to display labels. Unknown or unavailable
 * tools keep their original name and are flagged missing so old keys stay
 * readable and the UI can offer removing them.
 */
export const resolveApiKeyToolLabels = (
  allowedToolNames: string[],
  toolOptionByName: ReadonlyMap<string, ApiKeyToolOption>,
): ApiKeyToolLabel[] => {
  const seen = new Set<string>();
  const labels: ApiKeyToolLabel[] = [];
  for (const rawName of allowedToolNames) {
    const name = rawName.trim();
    if (!name || seen.has(name)) {
      continue;
    }
    seen.add(name);
    const option = toolOptionByName.get(name);
    if (!option) {
      labels.push({ name, label: name, missing: true });
      continue;
    }
    const label = option.label?.trim() || option.mcpName || name;
    labels.push({ name, label, missing: option.available === false });
  }
  return labels;
};

/** Prefix shared by backend-generated API keys. */
const API_KEY_PREFIX = 'sk-atb-';
/** Number of random alphabet characters after the prefix. */
const API_KEY_RANDOM_LENGTH = 48;
const API_KEY_ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789';
const API_KEY_MIN_LENGTH = 8;
const API_KEY_MAX_LENGTH = 256;

/**
 * Generate a `sk-atb-<48 characters>` secret matching the Rust generator.
 *
 * Uses `crypto.getRandomValues` with rejection sampling: bytes at or above 248
 * are dropped so every symbol of the 62-character alphabet stays uniform.
 */
export const generateRandomApiKeySecret = (): string => {
  const randomBytes = new Uint8Array(64);
  let suffix = '';
  while (suffix.length < API_KEY_RANDOM_LENGTH) {
    crypto.getRandomValues(randomBytes);
    for (const randomByte of randomBytes) {
      if (suffix.length >= API_KEY_RANDOM_LENGTH) {
        break;
      }
      if (randomByte >= 248) {
        continue;
      }
      suffix += API_KEY_ALPHABET[randomByte % API_KEY_ALPHABET.length];
    }
  }
  return `${API_KEY_PREFIX}${suffix}`;
};

/** Validation failure codes for a manually entered API key secret. */
export type CustomApiKeyValidationError =
  | 'empty'
  | 'too_short'
  | 'too_long'
  | 'invalid_chars';

/**
 * Validate a manually entered API key before submitting it.
 *
 * Mirrors the backend contract: trimmed, 8..=256 characters, visible ASCII only
 * (no spaces, newlines, control characters or non-ASCII).
 */
export const validateCustomApiKeyInput = (
  raw: string,
): CustomApiKeyValidationError | null => {
  const trimmed = raw.trim();
  if (!trimmed) {
    return 'empty';
  }
  if (trimmed.length < API_KEY_MIN_LENGTH) {
    return 'too_short';
  }
  if (trimmed.length > API_KEY_MAX_LENGTH) {
    return 'too_long';
  }
  if (!/^[\x21-\x7E]+$/.test(trimmed)) {
    return 'invalid_chars';
  }
  return null;
};

/** Locale-formatted last-used timestamp, or the caller's "never used" copy. */
export const resolveApiKeyLastUsedText = (
  lastUsedAt: string | null | undefined,
  language: string,
  neverUsedText: string,
): string => {
  const value = lastUsedAt?.trim();
  if (!value) {
    return neverUsedText;
  }
  const timestamp = Date.parse(value);
  if (!Number.isFinite(timestamp)) {
    return neverUsedText;
  }
  return new Date(timestamp).toLocaleString(language || undefined);
};
