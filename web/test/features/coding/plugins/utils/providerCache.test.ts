/// <reference types="node" />

import test, { mock } from 'node:test';
import assert from 'node:assert/strict';

import type { PluginProviderRow } from '../../../../../services/pluginsApi.ts';
import {
  invalidatePluginProvidersCache,
  loadPluginProvidersShared,
  refreshPluginProvidersShared,
} from '../../../../../features/coding/plugins/utils/providerCache.ts';

type ProviderReply = () => Promise<PluginProviderRow[]>;

const invocations: string[] = [];
let listReply: ProviderReply;
let refreshReply: ProviderReply;

const fakeInvoke = async (command: string): Promise<unknown> => {
  invocations.push(command);
  switch (command) {
    case 'plugins_list_providers':
      return listReply();
    case 'plugins_refresh_provider_models':
      return refreshReply();
    default:
      throw new Error(`unexpected command: ${command}`);
  }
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

const makeProviderRow = (id: string): PluginProviderRow => ({
  id,
  spec: `npm:demo-${id}`,
  name: id,
  npm: '@ai-sdk/openai-compatible',
  api: 'https://example.invalid/v1',
  methods: [],
  single: false,
  icon: '',
  usage: false,
  checkin: false,
  calls: true,
  renews: false,
  renewLead: 0,
  rotating: false,
  options: [],
  signedIn: true,
  authType: 'api_key',
  accountId: 'demo',
  fellBack: false,
  listError: '',
  accounts: [],
  models: [],
});

const resetCache = (): void => {
  invalidatePluginProvidersCache();
  invocations.length = 0;
  listReply = async () => [makeProviderRow('list')];
  refreshReply = async () => [makeProviderRow('refresh')];
};

test('a fresh listing is reused without calling the host again', async () => {
  resetCache();
  const firstRows = [makeProviderRow('alpha')];
  listReply = async () => firstRows;

  const first = await loadPluginProvidersShared();
  const second = await loadPluginProvidersShared();

  assert.equal(invocations.length, 1);
  assert.deepEqual(first, firstRows);
  assert.deepEqual(second, firstRows);
});

test('concurrent callers share one in-flight host request', async () => {
  resetCache();
  const deferred = createDeferred<PluginProviderRow[]>();
  listReply = () => deferred.promise;

  const first = loadPluginProvidersShared();
  const second = loadPluginProvidersShared();

  assert.equal(first, second);
  assert.equal(invocations.length, 1);

  deferred.resolve([makeProviderRow('shared')]);
  await Promise.all([first, second]);
});

test('an invalidated request cannot repopulate the cache when it lands late', async () => {
  resetCache();
  const staleReply = createDeferred<PluginProviderRow[]>();
  listReply = () => staleReply.promise;

  const staleLoad = loadPluginProvidersShared();
  invalidatePluginProvidersCache();

  const freshReply = createDeferred<PluginProviderRow[]>();
  listReply = () => freshReply.promise;
  const freshLoad = loadPluginProvidersShared();

  staleReply.resolve([makeProviderRow('stale')]);
  await staleLoad;
  freshReply.resolve([makeProviderRow('fresh')]);
  await freshLoad;

  const cached = await loadPluginProvidersShared();
  assert.deepEqual(cached.map((row) => row.id), ['fresh']);
  assert.deepEqual(invocations, ['plugins_list_providers', 'plugins_list_providers']);
});

test('an explicit load bypasses a fresh cache and replaces it', async () => {
  resetCache();
  const primedRows = [makeProviderRow('primed')];
  listReply = async () => primedRows;
  await loadPluginProvidersShared();

  const forcedRows = [makeProviderRow('forced')];
  listReply = async () => forcedRows;
  const forced = await loadPluginProvidersShared(true);

  assert.deepEqual(forced, forcedRows);
  assert.equal(invocations.length, 2);

  // The forced reply became the cache, so a normal call reuses it.
  const cached = await loadPluginProvidersShared();
  assert.deepEqual(cached, forcedRows);
  assert.equal(invocations.length, 2);
});

test('a rejected request clears the in-flight slot for the next caller', async () => {
  resetCache();
  listReply = async () => {
    throw new Error('host unavailable');
  };
  await assert.rejects(loadPluginProvidersShared(), /host unavailable/);

  const recoveredRows = [makeProviderRow('recovered')];
  listReply = async () => recoveredRows;
  const recovered = await loadPluginProvidersShared();

  assert.deepEqual(recovered, recoveredRows);
  assert.deepEqual(invocations, ['plugins_list_providers', 'plugins_list_providers']);
});

test('a cached listing expires after the TTL', async () => {
  resetCache();
  mock.timers.enable({ apis: ['Date'], now: Date.now() });
  try {
    const primedRows = [makeProviderRow('primed')];
    listReply = async () => primedRows;
    await loadPluginProvidersShared();
    assert.equal(invocations.length, 1);

    // The TTL check is strict (`elapsed < 30_000`), so the boundary re-probes.
    mock.timers.tick(30_000);

    const freshRows = [makeProviderRow('fresh')];
    listReply = async () => freshRows;
    const fresh = await loadPluginProvidersShared();
    assert.deepEqual(fresh, freshRows);
    assert.equal(invocations.length, 2);
  } finally {
    mock.timers.reset();
  }
});

test('an explicit refresh bypasses the cache and replaces its rows', async () => {
  resetCache();
  const primedRows = [makeProviderRow('primed')];
  listReply = async () => primedRows;
  await loadPluginProvidersShared();

  const refreshedRows = [makeProviderRow('refreshed')];
  refreshReply = async () => refreshedRows;
  const refreshed = await refreshPluginProvidersShared();

  assert.deepEqual(refreshed, refreshedRows);
  assert.deepEqual(invocations, [
    'plugins_list_providers',
    'plugins_refresh_provider_models',
  ]);

  const cached = await loadPluginProvidersShared();
  assert.deepEqual(cached, refreshedRows);
  assert.equal(invocations.length, 2);
});
