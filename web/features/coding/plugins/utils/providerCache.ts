/**
 * Page-level cache for the plugin provider listing.
 *
 * The listing costs one Bun host `providers` RPC, which runs every provider
 * plugin's models hook (real vendor network calls). The accounts, API key and
 * model route tabs therefore share one short-lived cache and one in-flight
 * request; explicit model refreshes bypass both.
 */

import {
  listPluginProviders,
  refreshPluginProviderModels,
  type PluginProviderRow,
} from '../../../../services/pluginsApi';

const CACHE_TTL_MS = 30_000;

let cachedProviders: { rows: PluginProviderRow[]; fetchedAt: number } | null = null;
let inflightProviders: Promise<PluginProviderRow[]> | null = null;
let cacheSeq = 0;

/** Drop the rows and detach any in-flight reply so it cannot land later. */
export function invalidatePluginProvidersCache(): void {
  cachedProviders = null;
  inflightProviders = null;
  cacheSeq += 1;
}

/**
 * One provider listing shared by every plugin center tab. Concurrent callers
 * share the in-flight host request; a revision bump makes an older reply a
 * no-op so an invalidated request never repopulates the cache.
 */
export function loadPluginProvidersShared(force = false): Promise<PluginProviderRow[]> {
  if (!force) {
    if (cachedProviders && Date.now() - cachedProviders.fetchedAt < CACHE_TTL_MS) {
      return Promise.resolve(cachedProviders.rows);
    }
    if (inflightProviders) {
      return inflightProviders;
    }
  }
  const seq = ++cacheSeq;
  const request = listPluginProviders()
    .then((rows) => {
      if (seq === cacheSeq) {
        cachedProviders = { rows, fetchedAt: Date.now() };
      }
      return rows;
    })
    .finally(() => {
      if (inflightProviders === request) {
        inflightProviders = null;
      }
    });
  inflightProviders = request;
  return request;
}

/** Force every plugin models hook to run again, then replace the cache. */
export async function refreshPluginProvidersShared(): Promise<PluginProviderRow[]> {
  invalidatePluginProvidersCache();
  const seq = ++cacheSeq;
  const rows = await refreshPluginProviderModels();
  if (seq === cacheSeq) {
    cachedProviders = { rows, fetchedAt: Date.now() };
  }
  return rows;
}
