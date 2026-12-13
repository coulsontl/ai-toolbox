/**
 * Pure helpers behind the plugin gateway API key workbench.
 *
 * Everything here is deterministic and dependency-free (type-only imports) so
 * it can be unit tested without React, Tauri or the Bun host.
 */

import type { PluginApiKeyView } from '@/services/pluginsApi';

/** Status segmented control value for the API key table. */
export type ApiKeyStatusFilter = 'all' | 'enabled' | 'disabled';

/** One resolved allowed-channel label, with its availability flag. */
export interface ApiKeyChannelLabel {
  id: string;
  label: string;
  /** The channel no longer exists in the current plugin/custom channel lists. */
  missing: boolean;
}

/**
 * Search by name, remark, masked preview and channel (id or display name),
 * then narrow by the enabled switch.
 */
export const filterApiKeys = (
  items: PluginApiKeyView[],
  search: string,
  statusFilter: ApiKeyStatusFilter,
  channelNameById?: ReadonlyMap<string, string>,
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
    const haystack = [
      item.name,
      item.remark,
      item.keyPreview,
      item.keyPrefix,
      item.keyLast4,
      ...item.allowedChannelIds,
      ...channelNames,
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
 * addresses are dropped; an unusable port yields no endpoints.
 */
export const deriveLanModelRouterEndpoints = (
  lanAddresses: string[],
  port: number,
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
    const base = `http://${address}:${port}/plugin/model-router`;
    endpoints.push({
      address,
      openai: `${base}/v1`,
      anthropic: base,
      gemini: `${base}/v1beta`,
    });
  }
  return endpoints;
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
