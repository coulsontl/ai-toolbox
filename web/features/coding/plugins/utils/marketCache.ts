/**
 * Page-level cache for the full plugin market listing.
 *
 * `getPluginMarketListings()` re-reads every market source cache, runs npm/dist
 * network probes and merges built-in entries, so the market page and the
 * installed plugins index share one unfiltered snapshot. There is no short TTL:
 * browsing tabs, market sources and search terms filters locally, and explicit
 * mutation / refresh / backend event triggers invalidate the cache.
 */

import {
  getPluginMarketListings,
  type MarketPluginListing,
} from '../../../../services/pluginsApi';

let cachedListings: MarketPluginListing[] | null = null;
let inflightListings: Promise<MarketPluginListing[]> | null = null;
let cacheSeq = 0;

/** Read the current unfiltered snapshot without triggering a host request. */
export function getCachedPluginMarketListings(): MarketPluginListing[] | null {
  return cachedListings;
}

/** Drop the cached listings and detach any in-flight reply so it cannot land later. */
export function invalidatePluginMarketListingsCache(): void {
  cachedListings = null;
  inflightListings = null;
  cacheSeq += 1;
}

/**
 * One full market listing shared by the market and installed views. Concurrent
 * callers share the in-flight host request; a cache revision bump makes an
 * older reply a no-op so an invalidated request never repopulates the cache.
 * `force` bypasses both the cache and any in-flight request.
 */
export function loadPluginMarketListingsShared(force = false): Promise<MarketPluginListing[]> {
  if (!force) {
    if (cachedListings) {
      return Promise.resolve(cachedListings);
    }
    if (inflightListings) {
      return inflightListings;
    }
  }
  const seq = ++cacheSeq;
  const request = getPluginMarketListings()
    .then((listings) => {
      if (seq === cacheSeq) {
        cachedListings = listings;
      }
      return listings;
    })
    .finally(() => {
      if (inflightListings === request) {
        inflightListings = null;
      }
    });
  inflightListings = request;
  return request;
}
