/**
 * Lightweight preview cache for plugin channel rows.
 *
 * The accounts page renders custom channels and local account metadata in a
 * fast lane (~5ms), while plugin providers need a slow Bun `providers` RPC.
 * To avoid a blank table or a sudden late insertion, the last successful
 * provider list is reduced to minimal display metadata and cached in
 * `localStorage`; placeholder rows are then rendered until the slow lane lands.
 *
 * Pure module: zero React / Tauri / JSON / `@/` runtime dependencies. Runtime
 * imports are relative TypeScript files so the plain Node test runner can load
 * it directly.
 */

import type {
  ChannelRateLimitConfig,
  ChannelRateLimitStatus,
  CustomChannelProtocol,
  InstalledPluginRecord,
  PluginProviderRow,
} from '../../../../services/pluginsApi.ts';
import type { ProxySelection } from '../../../../services/proxyPoolApi.ts';
import {
  CUSTOM_CHANNEL_PROTOCOLS,
  resolvePluginProviderSupportedProtocols,
  type ChannelListRow,
} from './customChannelHelpers.ts';

export const PROVIDER_PREVIEW_CACHE_STORAGE_KEY =
  'ai-toolbox:plugin-accounts:provider-preview-cache';
export const PROVIDER_PREVIEW_CACHE_VERSION = 1;
export const PROVIDER_PREVIEW_ICON_MAX_BYTES = 64 * 1024;
export const LOADING_PLUGIN_PLACEHOLDER_ID_PREFIX = '__loading_plugin__:';

/**
 * Minimal display metadata for one plugin provider row. Never contains
 * credentials, account details or full model lists.
 */
export interface PluginProviderPreviewSnapshot {
  id: string;
  spec: string;
  name: string;
  icon: string;
  npm: string;
  protocols: CustomChannelProtocol[];
}

interface ProviderPreviewCachePayload {
  version: number;
  snapshots: PluginProviderPreviewSnapshot[];
}

const CUSTOM_CHANNEL_PROTOCOL_SET = new Set<string>(CUSTOM_CHANNEL_PROTOCOLS);
const previewIconEncoder = new TextEncoder();

function trimmed(value: string | null | undefined): string {
  return typeof value === 'string' ? value.trim() : '';
}

function firstNonEmpty(...values: Array<string | null | undefined>): string {
  for (const value of values) {
    const text = trimmed(value);
    if (text) {
      return text;
    }
  }
  return '';
}

/** Icons above 64 KiB are omitted from the cache and fall back to the manifest icon. */
function normalizePreviewIcon(icon: unknown): string {
  if (typeof icon !== 'string' || icon === '') {
    return '';
  }
  if (icon.length > PROVIDER_PREVIEW_ICON_MAX_BYTES) {
    return '';
  }
  if (previewIconEncoder.encode(icon).length > PROVIDER_PREVIEW_ICON_MAX_BYTES) {
    return '';
  }
  return icon;
}

function sanitizeProtocolList(value: unknown): CustomChannelProtocol[] {
  if (!Array.isArray(value)) {
    return [];
  }
  const protocols: CustomChannelProtocol[] = [];
  const seen = new Set<string>();
  for (const entry of value) {
    if (typeof entry !== 'string') {
      continue;
    }
    const protocol = entry.trim();
    if (!CUSTOM_CHANNEL_PROTOCOL_SET.has(protocol) || seen.has(protocol)) {
      continue;
    }
    seen.add(protocol);
    protocols.push(protocol as CustomChannelProtocol);
  }
  return protocols;
}

function sanitizeSnapshot(raw: unknown): PluginProviderPreviewSnapshot | null {
  if (!raw || typeof raw !== 'object') {
    return null;
  }
  const record = raw as Record<string, unknown>;
  const id = typeof record.id === 'string' ? record.id.trim() : '';
  if (!id) {
    return null;
  }
  return {
    id,
    spec: typeof record.spec === 'string' ? record.spec : '',
    name: typeof record.name === 'string' ? record.name : '',
    icon: normalizePreviewIcon(record.icon),
    npm: typeof record.npm === 'string' ? record.npm : '',
    protocols: sanitizeProtocolList(record.protocols),
  };
}

function resolveStorage<T>(provided: T | null | undefined): T | null {
  if (provided !== undefined) {
    return provided;
  }
  try {
    if (typeof window !== 'undefined' && window.localStorage) {
      return window.localStorage as unknown as T;
    }
  } catch {
    return null;
  }
  try {
    const globalStorage = (globalThis as unknown as { localStorage?: T }).localStorage;
    return globalStorage ?? null;
  } catch {
    return null;
  }
}

/** Extract the minimal preview snapshots from real provider rows. */
export function buildProviderPreviewSnapshots(
  providers: readonly PluginProviderRow[],
): PluginProviderPreviewSnapshot[] {
  const snapshots: PluginProviderPreviewSnapshot[] = [];
  const seenIds = new Set<string>();
  for (const provider of providers ?? []) {
    const id = typeof provider.id === 'string' ? provider.id : '';
    if (!id.trim() || seenIds.has(id)) {
      continue;
    }
    seenIds.add(id);
    snapshots.push({
      id,
      spec: typeof provider.spec === 'string' ? provider.spec : '',
      name: typeof provider.name === 'string' ? provider.name : '',
      icon: normalizePreviewIcon(provider.icon),
      npm: typeof provider.npm === 'string' ? provider.npm : '',
      protocols: resolvePluginProviderSupportedProtocols(provider),
    });
  }
  return snapshots;
}

/** Read cached preview snapshots; corrupt or incompatible payloads yield `[]`. */
export function loadProviderPreviewSnapshots(
  storage?: Pick<Storage, 'getItem'> | null,
): PluginProviderPreviewSnapshot[] {
  const target = resolveStorage(storage);
  if (!target) {
    return [];
  }
  try {
    const raw = target.getItem(PROVIDER_PREVIEW_CACHE_STORAGE_KEY);
    if (!raw) {
      return [];
    }
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object') {
      return [];
    }
    const payload = parsed as Partial<ProviderPreviewCachePayload>;
    if (payload.version !== PROVIDER_PREVIEW_CACHE_VERSION || !Array.isArray(payload.snapshots)) {
      return [];
    }
    const snapshots: PluginProviderPreviewSnapshot[] = [];
    const seenIds = new Set<string>();
    for (const entry of payload.snapshots) {
      const snapshot = sanitizeSnapshot(entry);
      if (!snapshot || seenIds.has(snapshot.id)) {
        continue;
      }
      seenIds.add(snapshot.id);
      snapshots.push(snapshot);
    }
    return snapshots;
  } catch {
    return [];
  }
}

/** Persist minimal preview snapshots for the given real provider rows. */
export function saveProviderPreviewSnapshots(
  providers: readonly PluginProviderRow[],
  storage?: Pick<Storage, 'setItem'> | null,
): void {
  const target = resolveStorage(storage);
  if (!target) {
    return;
  }
  try {
    const payload: ProviderPreviewCachePayload = {
      version: PROVIDER_PREVIEW_CACHE_VERSION,
      snapshots: buildProviderPreviewSnapshots(providers),
    };
    target.setItem(PROVIDER_PREVIEW_CACHE_STORAGE_KEY, JSON.stringify(payload));
  } catch {
    // Preview cache is best-effort; quota / privacy-mode failures are ignored.
  }
}

export interface BuildLoadingPluginPlaceholderRowsParams {
  installedPlugins: readonly InstalledPluginRecord[];
  installedPluginsLoaded: boolean;
  loadedProviders: readonly PluginProviderRow[];
  previewSnapshots: readonly PluginProviderPreviewSnapshot[];
  accountCountByProvider: Readonly<Record<string, number>>;
  providerTags?: Readonly<Record<string, string[]>>;
  providerProxies?: Readonly<Record<string, ProxySelection>>;
  providerRateLimits?: Readonly<Record<string, ChannelRateLimitConfig>>;
  rateLimitStatuses?: Readonly<Record<string, ChannelRateLimitStatus>>;
}

interface LoadedProviderIndex {
  specs: Set<string>;
  ids: Set<string>;
  emptySpecIds: Set<string>;
}

interface PlaceholderLiveMetadata {
  accountCount: number;
  tags: string[];
  proxy: ProxySelection | null;
  rateLimit: ChannelRateLimitConfig | null;
}

function buildLoadedProviderIndex(
  loadedProviders: readonly PluginProviderRow[],
): LoadedProviderIndex {
  const specs = new Set<string>();
  const ids = new Set<string>();
  const emptySpecIds = new Set<string>();
  for (const provider of loadedProviders) {
    const id = trimmed(provider.id);
    const spec = trimmed(provider.spec);
    if (id) {
      ids.add(id);
    }
    if (spec) {
      specs.add(spec);
    } else if (id) {
      emptySpecIds.add(id);
    }
  }
  return { specs, ids, emptySpecIds };
}

/** Plugin identity keys used to match provider specs across old/new records. */
function getPluginIdentityKeys(plugin: InstalledPluginRecord): string[] {
  const keys: string[] = [];
  const seen = new Set<string>();
  for (const raw of [plugin.spec, plugin.packageName, plugin.id]) {
    const key = trimmed(raw);
    if (key && !seen.has(key)) {
      seen.add(key);
      keys.push(key);
    }
  }
  return keys;
}

function getDeclaredProviderIds(plugin: InstalledPluginRecord): string[] {
  const ids: string[] = [];
  const seen = new Set<string>();
  for (const raw of plugin.providers ?? []) {
    const id = trimmed(raw);
    if (id && !seen.has(id)) {
      seen.add(id);
      ids.push(id);
    }
  }
  return ids;
}

function isPluginLoaded(
  identityKeys: readonly string[],
  declaredProviderIds: readonly string[],
  loadedIndex: LoadedProviderIndex,
): boolean {
  if (identityKeys.some((key) => (
    loadedIndex.specs.has(key) || loadedIndex.emptySpecIds.has(key)
  ))) {
    return true;
  }
  return declaredProviderIds.some((id) => loadedIndex.ids.has(id));
}

function snapshotBelongsToPlugin(
  snapshot: PluginProviderPreviewSnapshot,
  identityKeys: readonly string[],
  declaredProviderIds: readonly string[],
): boolean {
  const spec = trimmed(snapshot.spec);
  if (spec) {
    return identityKeys.includes(spec);
  }
  const id = trimmed(snapshot.id);
  return id !== '' && declaredProviderIds.includes(id);
}

function resolveLiveMetadata(
  providerId: string,
  params: BuildLoadingPluginPlaceholderRowsParams,
): PlaceholderLiveMetadata {
  const accountCount = params.accountCountByProvider[providerId] ?? 0;
  const tags = params.providerTags?.[providerId] ?? [];
  const proxy = params.providerProxies?.[providerId] ?? null;
  const rateLimit = params.rateLimitStatuses?.[providerId]?.config
    ?? params.providerRateLimits?.[providerId]
    ?? null;
  return {
    accountCount,
    tags: [...tags],
    proxy,
    rateLimit,
  };
}

function createPlaceholderProvider(
  base: {
    id: string;
    spec: string;
    name: string;
    icon: string;
    npm: string;
  },
  metadata: PlaceholderLiveMetadata,
): PluginProviderRow {
  return {
    id: base.id,
    spec: base.spec,
    kind: 'plugin',
    name: base.name,
    tags: metadata.tags,
    npm: base.npm,
    api: '',
    methods: [],
    single: false,
    icon: base.icon,
    usage: false,
    checkin: false,
    calls: false,
    renews: false,
    renewLead: 0,
    rotating: false,
    options: [],
    proxy: metadata.proxy,
    rateLimit: metadata.rateLimit,
    signedIn: metadata.accountCount > 0,
    authType: '',
    accountId: '',
    fellBack: false,
    listError: '',
    accounts: [],
    models: [],
  };
}

function createPlaceholderRow(
  base: {
    id: string;
    spec: string;
    name: string;
    icon: string;
    npm: string;
    placeholderProtocols?: CustomChannelProtocol[];
    dynamic?: boolean;
  },
  params: BuildLoadingPluginPlaceholderRowsParams,
): ChannelListRow {
  const metadata = resolveLiveMetadata(base.id, params);
  return {
    provider: createPlaceholderProvider(base, metadata),
    customChannel: null,
    accountCount: metadata.accountCount,
    loadingPlaceholder: true,
    ...(base.dynamic ? { loadingPlaceholderDynamic: true } : {}),
    ...(base.placeholderProtocols !== undefined
      ? { placeholderProtocols: base.placeholderProtocols }
      : {}),
  };
}

/**
 * Build loading placeholder rows for enabled provider plugins whose rows have
 * not arrived from the slow provider probe yet.
 *
 * Priority per plugin: cached preview snapshots -> manifest-declared provider
 * ids -> one synthetic dynamic-provider row.
 */
export function buildLoadingPluginPlaceholderRows(
  params: BuildLoadingPluginPlaceholderRowsParams,
): ChannelListRow[] {
  const {
    installedPlugins,
    installedPluginsLoaded,
    loadedProviders,
    previewSnapshots,
  } = params;
  if (!installedPluginsLoaded || installedPlugins.length === 0) {
    return [];
  }

  const loadedIndex = buildLoadedProviderIndex(loadedProviders ?? []);
  const rows: ChannelListRow[] = [];
  const emittedIds = new Set<string>();
  const pushRow = (row: ChannelListRow) => {
    const rowId = trimmed(row.provider.id);
    if (!rowId || emittedIds.has(row.provider.id) || loadedIndex.ids.has(rowId)) {
      return;
    }
    emittedIds.add(row.provider.id);
    rows.push(row);
  };

  for (const plugin of installedPlugins) {
    if (!plugin.enabled || !plugin.hasProviderEntry) {
      continue;
    }
    const identityKeys = getPluginIdentityKeys(plugin);
    const declaredProviderIds = getDeclaredProviderIds(plugin);
    if (isPluginLoaded(identityKeys, declaredProviderIds, loadedIndex)) {
      continue;
    }

    const matchingSnapshots = (previewSnapshots ?? []).filter((snapshot) => (
      snapshotBelongsToPlugin(snapshot, identityKeys, declaredProviderIds)
    ));
    if (matchingSnapshots.length > 0) {
      for (const snapshot of matchingSnapshots) {
        const snapshotId = trimmed(snapshot.id);
        if (!snapshotId) {
          continue;
        }
        pushRow(createPlaceholderRow({
          id: snapshot.id,
          spec: snapshot.spec || plugin.spec || '',
          name: firstNonEmpty(snapshot.name, plugin.displayName, snapshot.id),
          icon: snapshot.icon || plugin.icon || '',
          npm: snapshot.npm ?? '',
          placeholderProtocols: Array.isArray(snapshot.protocols)
            ? [...snapshot.protocols]
            : [],
        }, params));
      }
      continue;
    }

    if (declaredProviderIds.length > 0) {
      const singleProvider = declaredProviderIds.length === 1;
      const singleProviderName = firstNonEmpty(
        plugin.displayName,
        plugin.packageName,
        declaredProviderIds[0],
      );
      for (const providerId of declaredProviderIds) {
        pushRow(createPlaceholderRow({
          id: providerId,
          spec: plugin.spec || '',
          name: singleProvider ? singleProviderName : providerId,
          icon: plugin.icon || '',
          npm: '',
        }, params));
      }
      continue;
    }

    pushRow(createPlaceholderRow({
      id: `${LOADING_PLUGIN_PLACEHOLDER_ID_PREFIX}${plugin.id}`,
      spec: plugin.spec || '',
      name: firstNonEmpty(
        plugin.displayName,
        plugin.packageName,
        plugin.spec,
        plugin.id,
      ),
      icon: plugin.icon || '',
      npm: '',
      dynamic: true,
    }, params));
  }

  return rows;
}
