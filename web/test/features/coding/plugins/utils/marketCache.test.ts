/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type { MarketPluginListing } from '../../../../../services/pluginsApi.ts';
import {
  getCachedPluginMarketListings,
  invalidatePluginMarketListingsCache,
  loadPluginMarketListingsShared,
} from '../../../../../features/coding/plugins/utils/marketCache.ts';

type ListingsReply = () => Promise<MarketPluginListing[]>;

const invocations: string[] = [];
let listReply: ListingsReply;

const fakeInvoke = async (command: string): Promise<unknown> => {
  invocations.push(command);
  if (command === 'plugins_market_listings') {
    return listReply();
  }
  throw new Error(`unexpected command: ${command}`);
};

// The service layer only reaches Tauri through `window.__TAURI_INTERNALS__`
// at call time, so a fake bridge keeps this test free of the real host.
(globalThis as unknown as { window: unknown }).window = {
  __TAURI_INTERNALS__: { invoke: fakeInvoke },
};

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
}

const createDeferred = <T>(): Deferred<T> => {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((resolvePromise) => {
    resolve = resolvePromise;
  });
  return { promise, resolve };
};

const makeListing = (packageName: string): MarketPluginListing => ({
  package: packageName,
  name: packageName,
  icon: '',
  providers: [],
  community: false,
  kind: 'provider',
  summary: {},
  marketIds: ['magpie-community'],
  installed: false,
  description: '',
});

const resetCache = (): void => {
  invalidatePluginMarketListingsCache();
  invocations.length = 0;
  listReply = async () => [makeListing('default')];
};

test('the cached snapshot is available synchronously once a listing loaded', async () => {
  resetCache();
  assert.equal(getCachedPluginMarketListings(), null);

  const rows = [makeListing('alpha')];
  listReply = async () => rows;
  const loaded = await loadPluginMarketListingsShared();

  assert.deepEqual(loaded, rows);
  assert.deepEqual(getCachedPluginMarketListings(), rows);

  invalidatePluginMarketListingsCache();
  assert.equal(getCachedPluginMarketListings(), null);
});

test('a cached listing is reused without calling the host again', async () => {
  resetCache();
  const firstRows = [makeListing('alpha')];
  listReply = async () => firstRows;

  const first = await loadPluginMarketListingsShared();
  const second = await loadPluginMarketListingsShared();

  assert.equal(invocations.length, 1);
  assert.deepEqual(first, firstRows);
  assert.deepEqual(second, firstRows);
});

test('concurrent callers share one in-flight host request', async () => {
  resetCache();
  const deferred = createDeferred<MarketPluginListing[]>();
  listReply = () => deferred.promise;

  const first = loadPluginMarketListingsShared();
  const second = loadPluginMarketListingsShared();

  assert.equal(first, second);
  assert.equal(invocations.length, 1);

  deferred.resolve([makeListing('shared')]);
  await Promise.all([first, second]);
});

test('an invalidated request cannot repopulate the cache when it lands late', async () => {
  resetCache();
  const staleReply = createDeferred<MarketPluginListing[]>();
  listReply = () => staleReply.promise;

  const staleLoad = loadPluginMarketListingsShared();
  invalidatePluginMarketListingsCache();

  const freshReply = createDeferred<MarketPluginListing[]>();
  listReply = () => freshReply.promise;
  const freshLoad = loadPluginMarketListingsShared();

  staleReply.resolve([makeListing('stale')]);
  await staleLoad;
  freshReply.resolve([makeListing('fresh')]);
  await freshLoad;

  assert.deepEqual(
    getCachedPluginMarketListings()?.map((item) => item.package),
    ['fresh'],
  );
  const cached = await loadPluginMarketListingsShared();
  assert.deepEqual(cached.map((item) => item.package), ['fresh']);
  assert.deepEqual(invocations, ['plugins_market_listings', 'plugins_market_listings']);
});

test('a forced load bypasses the cache and replaces it', async () => {
  resetCache();
  const primedRows = [makeListing('primed')];
  listReply = async () => primedRows;
  await loadPluginMarketListingsShared();

  const forcedRows = [makeListing('forced')];
  listReply = async () => forcedRows;
  const forced = await loadPluginMarketListingsShared(true);

  assert.deepEqual(forced, forcedRows);
  assert.equal(invocations.length, 2);

  // The forced reply became the cache, so a normal call reuses it.
  const cached = await loadPluginMarketListingsShared();
  assert.deepEqual(cached, forcedRows);
  assert.equal(invocations.length, 2);
});

test('a forced load supersedes an in-flight request so the stale reply cannot win', async () => {
  resetCache();
  const staleReply = createDeferred<MarketPluginListing[]>();
  listReply = () => staleReply.promise;
  const staleLoad = loadPluginMarketListingsShared();

  const forcedReply = createDeferred<MarketPluginListing[]>();
  listReply = () => forcedReply.promise;
  const forcedLoad = loadPluginMarketListingsShared(true);

  forcedReply.resolve([makeListing('forced')]);
  await forcedLoad;
  staleReply.resolve([makeListing('stale')]);
  await staleLoad;

  assert.deepEqual(
    getCachedPluginMarketListings()?.map((item) => item.package),
    ['forced'],
  );
  assert.equal(invocations.length, 2);
});

test('a rejected request clears the in-flight slot for the next caller', async () => {
  resetCache();
  listReply = async () => {
    throw new Error('host unavailable');
  };
  await assert.rejects(loadPluginMarketListingsShared(), /host unavailable/);

  const recoveredRows = [makeListing('recovered')];
  listReply = async () => recoveredRows;
  const recovered = await loadPluginMarketListingsShared();

  assert.deepEqual(recovered, recoveredRows);
  assert.deepEqual(invocations, ['plugins_market_listings', 'plugins_market_listings']);
});
