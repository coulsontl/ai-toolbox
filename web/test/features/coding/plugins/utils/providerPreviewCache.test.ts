/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type {
  ChannelRateLimitConfig,
  ChannelRateLimitStatus,
  InstalledPluginRecord,
  PluginProviderModel,
  PluginProviderRow,
} from '../../../../../services/pluginsApi.ts';
import type { ProxySelection } from '../../../../../services/proxyPoolApi.ts';
import {
  buildLoadingPluginPlaceholderRows,
  buildProviderPreviewSnapshots,
  loadProviderPreviewSnapshots,
  PROVIDER_PREVIEW_CACHE_STORAGE_KEY,
  saveProviderPreviewSnapshots,
  type PluginProviderPreviewSnapshot,
} from '../../../../../features/coding/plugins/utils/providerPreviewCache.ts';

const modelFixture = (patch: Partial<PluginProviderModel> = {}): PluginProviderModel => ({
  id: 'model-1',
  name: 'Model 1',
  npm: '',
  url: '',
  apiId: '',
  context: 0,
  input: 0,
  output: 0,
  reasoning: false,
  image: false,
  imageSaid: false,
  inputs: [],
  inputsSaid: false,
  outputs: [],
  outputsSaid: false,
  released: '',
  variants: [],
  free: false,
  rate: 0,
  rateWas: 0,
  fast: false,
  serviceTiers: [],
  decides: false,
  searches: false,
  also: [],
  ...patch,
});

const providerFixture = (patch: Partial<PluginProviderRow> = {}): PluginProviderRow => ({
  id: 'provider-1',
  spec: 'magpie:one',
  name: 'Provider One',
  npm: '@ai-sdk/openai-compatible',
  api: '',
  methods: [],
  single: false,
  icon: '',
  usage: false,
  checkin: false,
  calls: false,
  renews: false,
  renewLead: 0,
  rotating: false,
  options: [],
  signedIn: false,
  authType: '',
  accountId: '',
  fellBack: false,
  listError: '',
  accounts: [],
  models: [],
  ...patch,
});

const pluginFixture = (patch: Partial<InstalledPluginRecord> = {}): InstalledPluginRecord => ({
  id: 'plugin-1',
  spec: 'magpie:one',
  packageName: 'magpie-one',
  displayName: 'Plugin One',
  version: '1.0.0',
  kind: 'provider',
  enabled: true,
  sourceType: 'npm',
  localPath: '',
  middlewareEntry: '',
  hasProviderEntry: true,
  providers: ['provider-1'],
  options: {},
  summary: {},
  icon: '',
  installedAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
  ...patch,
});

const snapshotFixture = (
  patch: Partial<PluginProviderPreviewSnapshot> = {},
): PluginProviderPreviewSnapshot => ({
  id: 'provider-1',
  spec: 'magpie:one',
  name: 'Provider One',
  icon: '',
  npm: '@ai-sdk/openai-compatible',
  protocols: [],
  ...patch,
});

function createStorage(initial: Record<string, string> = {}) {
  const values = new Map(Object.entries(initial));
  return {
    values,
    getItem: (key: string): string | null => values.get(key) ?? null,
    setItem: (key: string, value: string): void => {
      values.set(key, value);
    },
  };
}

test('buildProviderPreviewSnapshots keeps minimal metadata and omits oversized icons', () => {
  const icon = 'data:image/png;base64,abc';
  const oversizedIcon = 'x'.repeat(64 * 1024 + 1);
  const snapshots = buildProviderPreviewSnapshots([
    providerFixture({
      id: 'p1',
      spec: 'magpie:one',
      name: 'One',
      icon,
      npm: '@ai-sdk/openai',
      models: [modelFixture({ npm: '@ai-sdk/anthropic', also: ['@ai-sdk/google'] })],
    }),
    providerFixture({
      id: 'p2',
      spec: 'magpie:two',
      name: 'Two',
      icon: oversizedIcon,
    }),
  ]);

  assert.equal(snapshots.length, 2);
  assert.deepEqual(snapshots[0], {
    id: 'p1',
    spec: 'magpie:one',
    name: 'One',
    icon,
    npm: '@ai-sdk/openai',
    protocols: ['openai-responses', 'anthropic', 'gemini'],
  });
  assert.deepEqual(
    Object.keys(snapshots[0]).sort(),
    ['icon', 'id', 'name', 'npm', 'protocols', 'spec'],
  );
  assert.equal(snapshots[1].icon, '');
});

test('preview cache round-trips minimal snapshots and drives placeholder rows', () => {
  const storage = createStorage();
  const icon = 'data:image/png;base64,abc';
  const providers = [
    providerFixture({
      id: 'p1',
      spec: 'magpie:one',
      name: 'One',
      icon,
      npm: '@ai-sdk/anthropic',
      models: [modelFixture({ npm: '@ai-sdk/anthropic' })],
    }),
    providerFixture({
      id: 'p2',
      spec: 'magpie:two',
      name: 'Two',
      icon: 'x'.repeat(64 * 1024 + 1),
    }),
  ];

  saveProviderPreviewSnapshots(providers, storage);
  const raw = storage.values.get(PROVIDER_PREVIEW_CACHE_STORAGE_KEY);
  assert.ok(raw);
  const parsed = JSON.parse(raw) as { version: number; snapshots: unknown[] };
  assert.equal(parsed.version, 1);
  assert.equal(parsed.snapshots.length, 2);

  const loaded = loadProviderPreviewSnapshots(storage);
  assert.deepEqual(loaded, buildProviderPreviewSnapshots(providers));

  const rows = buildLoadingPluginPlaceholderRows({
    installedPlugins: [
      pluginFixture({
        id: 'plugin-1',
        spec: 'magpie:one',
        displayName: 'Plugin One',
        icon: 'manifest-icon-one',
      }),
      pluginFixture({
        id: 'plugin-2',
        spec: 'magpie:two',
        packageName: 'magpie-two',
        displayName: 'Plugin Two',
        icon: 'manifest-icon-two',
        providers: ['p2'],
      }),
    ],
    installedPluginsLoaded: true,
    loadedProviders: [],
    previewSnapshots: loaded,
    accountCountByProvider: {},
  });

  assert.equal(rows.length, 2);
  const first = rows.find((row) => row.provider.id === 'p1');
  assert.ok(first);
  assert.equal(first.loadingPlaceholder, true);
  assert.equal(first.loadingPlaceholderDynamic, undefined);
  assert.equal(first.provider.name, 'One');
  assert.equal(first.provider.icon, icon);
  assert.equal(first.provider.npm, '@ai-sdk/anthropic');
  assert.deepEqual(first.placeholderProtocols, ['anthropic']);
  assert.deepEqual(first.provider.models, []);

  // Oversized icons are not cached; placeholders fall back to the manifest icon.
  const second = rows.find((row) => row.provider.id === 'p2');
  assert.ok(second);
  assert.equal(second.provider.icon, 'manifest-icon-two');
});

test('buildLoadingPluginPlaceholderRows ignores disabled and uninstalled plugins', () => {
  const previewSnapshots = [
    snapshotFixture({ id: 'p-disabled', spec: 'magpie:disabled' }),
    snapshotFixture({ id: 'p-removed', spec: 'magpie:removed' }),
    snapshotFixture({ id: 'p-active', spec: 'magpie:active' }),
  ];
  const rows = buildLoadingPluginPlaceholderRows({
    installedPlugins: [
      pluginFixture({
        id: 'plugin-disabled',
        spec: 'magpie:disabled',
        enabled: false,
        providers: ['p-disabled'],
      }),
      pluginFixture({
        id: 'plugin-active',
        spec: 'magpie:active',
        providers: ['p-active'],
      }),
    ],
    installedPluginsLoaded: true,
    loadedProviders: [],
    previewSnapshots,
    accountCountByProvider: {},
  });

  assert.deepEqual(rows.map((row) => row.provider.id), ['p-active']);
  assert.equal(
    buildLoadingPluginPlaceholderRows({
      installedPlugins: [pluginFixture()],
      installedPluginsLoaded: false,
      loadedProviders: [],
      previewSnapshots,
      accountCountByProvider: {},
    }).length,
    0,
  );
});

test('buildLoadingPluginPlaceholderRows skips loaded plugins and dedupes snapshots', () => {
  const installedPlugins = [
    pluginFixture({
      id: 'plugin-loaded-spec',
      spec: 'magpie:loaded',
      packageName: 'pkg-loaded',
      providers: ['p-loaded'],
    }),
    pluginFixture({
      id: 'plugin-loaded-package',
      spec: 'magpie:loaded-package',
      packageName: 'magpie:loaded-package-alias',
      providers: ['p-loaded-package'],
    }),
    pluginFixture({
      id: 'plugin:by-id',
      spec: 'magpie:loaded-id',
      packageName: 'pkg-loaded-id',
      providers: ['p-loaded-id'],
    }),
    pluginFixture({
      id: 'plugin-legacy',
      spec: 'magpie:legacy',
      packageName: 'pkg-legacy',
      providers: ['legacy-provider'],
    }),
    pluginFixture({
      id: 'plugin-unloaded',
      spec: 'magpie:unloaded',
      providers: ['p-unloaded'],
    }),
  ];
  const loadedProviders = [
    providerFixture({ id: 'p-loaded', spec: 'magpie:loaded' }),
    providerFixture({ id: 'p-loaded-package', spec: 'magpie:loaded-package-alias' }),
    providerFixture({ id: 'p-loaded-id', spec: 'plugin:by-id' }),
    providerFixture({ id: 'legacy-provider', spec: '' }),
  ];
  const previewSnapshots = [
    snapshotFixture({ id: 'p-loaded', spec: 'magpie:loaded' }),
    snapshotFixture({ id: 'p-unloaded', spec: 'magpie:unloaded' }),
    snapshotFixture({ id: 'p-unloaded', spec: 'magpie:unloaded' }),
  ];

  const rows = buildLoadingPluginPlaceholderRows({
    installedPlugins,
    installedPluginsLoaded: true,
    loadedProviders,
    previewSnapshots,
    accountCountByProvider: {},
  });

  assert.deepEqual(rows.map((row) => row.provider.id), ['p-unloaded']);
});

test('buildLoadingPluginPlaceholderRows falls back to manifest provider declarations', () => {
  const rows = buildLoadingPluginPlaceholderRows({
    installedPlugins: [
      pluginFixture({
        id: 'single',
        spec: 'magpie:single',
        packageName: 'single-pkg',
        displayName: 'Single Plugin',
        providers: ['solo'],
        icon: 'single-icon',
      }),
      pluginFixture({
        id: 'single-pkg-only',
        spec: 'magpie:single-pkg',
        packageName: 'pkg-only-name',
        displayName: '',
        providers: ['solo-pkg'],
        icon: 'pkg-icon',
      }),
      pluginFixture({
        id: 'multi',
        spec: 'magpie:multi',
        packageName: 'multi-pkg',
        displayName: 'Multi Plugin',
        providers: ['m-a', 'm-b'],
        icon: 'multi-icon',
      }),
    ],
    installedPluginsLoaded: true,
    loadedProviders: [],
    previewSnapshots: [],
    accountCountByProvider: {},
  });

  assert.equal(rows.length, 4);
  const solo = rows.find((row) => row.provider.id === 'solo');
  assert.ok(solo);
  assert.equal(solo.provider.name, 'Single Plugin');
  assert.equal(solo.provider.icon, 'single-icon');
  assert.equal(solo.provider.spec, 'magpie:single');
  assert.equal(solo.loadingPlaceholder, true);
  assert.equal(solo.placeholderProtocols, undefined);

  const soloByPackage = rows.find((row) => row.provider.id === 'solo-pkg');
  assert.ok(soloByPackage);
  assert.equal(soloByPackage.provider.name, 'pkg-only-name');

  const multi = rows.filter((row) => row.provider.id.startsWith('m-'));
  assert.deepEqual(
    multi.map((row) => [row.provider.id, row.provider.name]),
    [['m-a', 'm-a'], ['m-b', 'm-b']],
  );
  assert.ok(multi.every((row) => (
    row.provider.spec === 'magpie:multi'
    && row.provider.icon === 'multi-icon'
    && row.loadingPlaceholder === true
  )));
});

test('buildLoadingPluginPlaceholderRows synthesizes one row for uncached dynamic plugins', () => {
  const rows = buildLoadingPluginPlaceholderRows({
    installedPlugins: [
      pluginFixture({
        id: 'plugin-dyn',
        spec: 'magpie:dyn',
        packageName: 'dyn-pkg',
        displayName: '',
        providers: [],
        icon: 'dyn-icon',
      }),
    ],
    installedPluginsLoaded: true,
    loadedProviders: [],
    previewSnapshots: [],
    accountCountByProvider: {},
  });

  assert.equal(rows.length, 1);
  const row = rows[0];
  assert.equal(row.provider.id, '__loading_plugin__:plugin-dyn');
  assert.equal(row.provider.name, 'dyn-pkg');
  assert.equal(row.provider.spec, 'magpie:dyn');
  assert.equal(row.provider.icon, 'dyn-icon');
  assert.equal(row.loadingPlaceholder, true);
  assert.equal(row.loadingPlaceholderDynamic, true);
  assert.equal(row.accountCount, 0);
  assert.deepEqual(row.provider.models, []);
});

test('buildLoadingPluginPlaceholderRows merges live tags, proxy, rate limit and accounts', () => {
  const liveConfig: ChannelRateLimitConfig = {
    scope: 'channel',
    windowMode: 'fixed',
    rpm: 60,
  };
  const storedConfig: ChannelRateLimitConfig = {
    scope: 'channel',
    windowMode: 'sliding',
    rpm: 30,
  };
  const fallbackConfig: ChannelRateLimitConfig = {
    scope: 'per_credential',
    windowMode: 'fixed',
    rpd: 100,
  };
  const proxy: ProxySelection = { mode: 'profile', proxyId: 'proxy-1' };
  const rateLimitStatuses: Record<string, ChannelRateLimitStatus> = {
    'p-live': {
      channelId: 'p-live',
      config: liveConfig,
      exhausted: false,
      subjects: [],
    },
  };

  const rows = buildLoadingPluginPlaceholderRows({
    installedPlugins: [
      pluginFixture({ id: 'plugin-live', spec: 'magpie:live', providers: ['p-live'] }),
      pluginFixture({ id: 'plugin-stored', spec: 'magpie:stored', providers: ['p-stored'] }),
      pluginFixture({ id: 'plugin-none', spec: 'magpie:none', providers: ['p-none'] }),
    ],
    installedPluginsLoaded: true,
    loadedProviders: [],
    previewSnapshots: [],
    accountCountByProvider: { 'p-live': 3, 'p-stored': 1 },
    providerTags: { 'p-live': ['vip', 'prod'], 'p-stored': ['backup'] },
    providerProxies: {
      'p-live': proxy,
      'p-stored': { mode: 'direct' },
    },
    providerRateLimits: {
      'p-live': storedConfig,
      'p-stored': fallbackConfig,
    },
    rateLimitStatuses,
  });

  const live = rows.find((row) => row.provider.id === 'p-live');
  assert.ok(live);
  assert.equal(live.accountCount, 3);
  assert.deepEqual(live.provider.tags, ['vip', 'prod']);
  assert.deepEqual(live.provider.proxy, proxy);
  assert.deepEqual(live.provider.rateLimit, liveConfig);
  assert.deepEqual(live.provider.models, []);

  const stored = rows.find((row) => row.provider.id === 'p-stored');
  assert.ok(stored);
  assert.equal(stored.accountCount, 1);
  assert.deepEqual(stored.provider.tags, ['backup']);
  assert.deepEqual(stored.provider.proxy, { mode: 'direct' });
  assert.deepEqual(stored.provider.rateLimit, fallbackConfig);

  const none = rows.find((row) => row.provider.id === 'p-none');
  assert.ok(none);
  assert.equal(none.accountCount, 0);
  assert.deepEqual(none.provider.tags, []);
  assert.equal(none.provider.proxy, null);
  assert.equal(none.provider.rateLimit, null);
});

test('preview cache tolerates corrupt, incompatible and throwing storage', () => {
  assert.deepEqual(loadProviderPreviewSnapshots(null), []);
  assert.deepEqual(loadProviderPreviewSnapshots(createStorage()), []);
  assert.deepEqual(
    loadProviderPreviewSnapshots(createStorage({
      [PROVIDER_PREVIEW_CACHE_STORAGE_KEY]: '{broken',
    })),
    [],
  );
  assert.deepEqual(
    loadProviderPreviewSnapshots(createStorage({
      [PROVIDER_PREVIEW_CACHE_STORAGE_KEY]: JSON.stringify({
        version: 2,
        snapshots: [{ id: 'p1' }],
      }),
    })),
    [],
  );
  assert.deepEqual(
    loadProviderPreviewSnapshots(createStorage({
      [PROVIDER_PREVIEW_CACHE_STORAGE_KEY]: JSON.stringify({
        version: 1,
        snapshots: 'not-an-array',
      }),
    })),
    [],
  );

  const throwingStorage = {
    getItem: (): string | null => {
      throw new Error('storage denied');
    },
    setItem: (): void => {
      throw new Error('storage denied');
    },
  };
  assert.deepEqual(loadProviderPreviewSnapshots(throwingStorage), []);
  assert.doesNotThrow(() => {
    saveProviderPreviewSnapshots([providerFixture()], throwingStorage);
  });

  const mixed = createStorage({
    [PROVIDER_PREVIEW_CACHE_STORAGE_KEY]: JSON.stringify({
      version: 1,
      snapshots: [
        null,
        { id: '' },
        {
          id: 'p1',
          spec: 'magpie:one',
          name: 'One',
          icon: 'x'.repeat(64 * 1024 + 1),
          npm: 'pkg',
          protocols: ['anthropic', 'bogus', 'anthropic'],
        },
        { id: 'p1', spec: 'duplicate' },
      ],
    }),
  });
  assert.deepEqual(loadProviderPreviewSnapshots(mixed), [
    {
      id: 'p1',
      spec: 'magpie:one',
      name: 'One',
      icon: '',
      npm: 'pkg',
      protocols: ['anthropic'],
    },
  ]);
});
