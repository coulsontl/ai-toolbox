/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import type {
  InstalledPluginRecord,
  PluginAccountSummary,
  PluginProviderRow,
} from '../../../../../services/pluginsApi.ts';
import {
  countActivePluginAccounts,
  countFallbackPluginAccountsFromInstalled,
  createCoalescedAsyncRunner,
  isCustomProviderRow,
  pruneDisabledApiKeyChannelOptions,
  pruneDisabledPluginProviders,
} from '../../../../../features/coding/plugins/utils/pluginProviderSync.ts';

const deferred = <T,>() => {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
};

const makeProviderRow = (
  id: string,
  spec: string,
  overrides: Partial<PluginProviderRow> = {},
): PluginProviderRow => ({
  id,
  spec,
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
  accountId: id,
  fellBack: false,
  listError: '',
  accounts: [],
  models: [],
  ...overrides,
});

const makeInstalledPlugin = (
  id: string,
  spec: string,
  overrides: Partial<InstalledPluginRecord> = {},
): InstalledPluginRecord => ({
  id,
  spec,
  packageName: id,
  displayName: id,
  version: '1.0.0',
  kind: 'provider',
  enabled: true,
  sourceType: 'npm',
  localPath: '',
  middlewareEntry: '',
  hasProviderEntry: true,
  providers: [id],
  options: {},
  summary: {},
  icon: '',
  installedAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
  ...overrides,
});

const makeAccount = (
  account: string,
  provider: string,
  overrides: Partial<PluginAccountSummary> = {},
): PluginAccountSummary => ({
  account,
  provider,
  authType: 'api',
  hasAccess: true,
  hasRefresh: false,
  hasKey: true,
  displayName: account,
  enabled: true,
  sortIndex: 0,
  ...overrides,
});

test('pruneDisabledPluginProviders keeps the cold-start list untouched', () => {
  const providers = [makeProviderRow('alpha', 'npm:alpha')];
  const result = pruneDisabledPluginProviders(providers, [], false);
  assert.equal(result, providers);
  assert.deepEqual(result, providers);
});

test('pruneDisabledPluginProviders removes every plugin row when none is enabled', () => {
  const providers = [
    makeProviderRow('alpha', 'npm:alpha'),
    makeProviderRow('beta', 'npm:beta'),
  ];
  const installed = [
    makeInstalledPlugin('alpha', 'npm:alpha', { enabled: false }),
  ];
  assert.deepEqual(pruneDisabledPluginProviders(providers, installed, true), []);
});

test('pruneDisabledPluginProviders keeps enabled provider plugins and custom channels', () => {
  const alpha = makeProviderRow('alpha', 'npm:alpha');
  const beta = makeProviderRow('beta', 'npm:beta');
  const gamma = makeProviderRow('gamma', 'npm:gamma');
  const noEntry = makeProviderRow('delta', 'npm:delta');
  const whitespaceSpec = makeProviderRow('epsilon', '   ');
  const customById = makeProviderRow('custom-123', '', {
    kind: 'custom',
  });
  const customBySpec = makeProviderRow('legacy-channel', 'builtin:custom-channel', {
    kind: 'custom',
  });
  const providers = [
    alpha,
    beta,
    gamma,
    noEntry,
    whitespaceSpec,
    customById,
    customBySpec,
  ];
  const installed = [
    makeInstalledPlugin('alpha', '  npm:alpha  '),
    makeInstalledPlugin('beta', 'npm:beta', { enabled: false }),
    // Disabled plugin rows are not part of the enabled provider set.
    makeInstalledPlugin('gamma', 'npm:gamma', { hasProviderEntry: false }),
    makeInstalledPlugin('delta', 'npm:delta', { hasProviderEntry: false }),
    makeInstalledPlugin('blank', '   '),
  ];

  const result = pruneDisabledPluginProviders(providers, installed, true);

  assert.deepEqual(
    result.map((provider) => provider.id),
    ['alpha', 'custom-123', 'legacy-channel'],
  );
  assert.equal(result[0], alpha);
  assert.equal(result[1], customById);
  assert.equal(result[2], customBySpec);
});

test('pruneDisabledPluginProviders returns the original reference when nothing is removed', () => {
  const providers = [
    makeProviderRow('alpha', 'npm:alpha'),
    makeProviderRow('custom-1', 'builtin:custom-channel'),
  ];
  const installed = [makeInstalledPlugin('alpha', 'npm:alpha')];
  const result = pruneDisabledPluginProviders(providers, installed, true);
  assert.equal(result, providers);
});

interface ChannelOptionFixture {
  id: string;
  source: 'plugin' | 'custom';
  pluginSpec?: string;
}

test('pruneDisabledApiKeyChannelOptions keeps the cold-start list untouched', () => {
  const options: ChannelOptionFixture[] = [
    { id: 'alpha', source: 'plugin', pluginSpec: 'npm:alpha' },
    { id: 'custom-1', source: 'custom' },
  ];
  const result = pruneDisabledApiKeyChannelOptions(options, [], false);
  assert.equal(result, options);
});

test('pruneDisabledApiKeyChannelOptions drops plugin options without an enabled provider plugin', () => {
  const options: ChannelOptionFixture[] = [
    { id: 'alpha', source: 'plugin', pluginSpec: 'npm:alpha' },
    { id: 'legacy', source: 'plugin' },
    { id: 'custom-1', source: 'custom' },
  ];
  const installed = [
    makeInstalledPlugin('alpha', 'npm:alpha', { enabled: false }),
    makeInstalledPlugin('beta', 'npm:beta', { hasProviderEntry: false }),
  ];
  const result = pruneDisabledApiKeyChannelOptions(options, installed, true);
  assert.deepEqual(result, [{ id: 'custom-1', source: 'custom' }]);
});

test('pruneDisabledApiKeyChannelOptions keeps only enabled provider specs and always keeps custom', () => {
  const options: ChannelOptionFixture[] = [
    { id: 'alpha', source: 'plugin', pluginSpec: '  npm:alpha ' },
    { id: 'beta', source: 'plugin', pluginSpec: 'npm:beta' },
    { id: 'removed', source: 'plugin', pluginSpec: 'npm:removed' },
    { id: 'missing-spec', source: 'plugin' },
    { id: 'custom-1', source: 'custom' },
    { id: 'legacy-channel', source: 'custom', pluginSpec: 'npm:removed' },
  ];
  const installed = [
    makeInstalledPlugin('alpha', 'npm:alpha'),
    makeInstalledPlugin('beta', 'npm:beta', { enabled: false }),
    makeInstalledPlugin('no-entry', 'npm:no-entry', { hasProviderEntry: false }),
  ];
  const result = pruneDisabledApiKeyChannelOptions(options, installed, true);
  assert.deepEqual(
    result.map((option) => option.id),
    ['alpha', 'missing-spec', 'custom-1', 'legacy-channel'],
  );
});

test('pruneDisabledApiKeyChannelOptions returns the original reference when unchanged', () => {
  const options: ChannelOptionFixture[] = [
    { id: 'alpha', source: 'plugin', pluginSpec: 'npm:alpha' },
    { id: 'custom-1', source: 'custom' },
  ];
  const installed = [makeInstalledPlugin('alpha', 'npm:alpha')];
  const result = pruneDisabledApiKeyChannelOptions(options, installed, true);
  assert.equal(result, options);
});

test('countActivePluginAccounts ignores stale accounts from disabled or removed plugins', () => {
  const accounts = [
    makeAccount('alpha#1', 'alpha'),
    makeAccount('alpha#2', 'alpha', { enabled: false }),
    makeAccount('beta#1', 'beta'),
    makeAccount('custom-1#key', 'custom-1'),
  ];
  const activeProviders = [{ id: 'alpha' }, { id: 'custom-1' }];
  assert.equal(countActivePluginAccounts(accounts, activeProviders), 3);
  assert.equal(countActivePluginAccounts(accounts, []), 0);
  assert.equal(countActivePluginAccounts([], activeProviders), 0);
});

test('isCustomProviderRow trusts a non-empty spec over a custom- prefixed id', () => {
  assert.equal(
    isCustomProviderRow({ id: 'custom-123', spec: 'npm:alpha' }),
    false,
  );
  assert.equal(
    isCustomProviderRow({ id: 'custom-123', spec: '  npm:alpha  ' }),
    false,
  );
  assert.equal(
    isCustomProviderRow({ id: 'plugin-row', spec: 'builtin:custom-channel' }),
    true,
  );
  assert.equal(isCustomProviderRow({ id: 'custom-123', spec: '' }), true);
  assert.equal(isCustomProviderRow({ id: 'custom-123', spec: '   ' }), true);
  assert.equal(isCustomProviderRow({ id: 'alpha', spec: '' }), false);
});

test('countFallbackPluginAccountsFromInstalled keeps every account before installed plugins load', () => {
  const accounts = [
    makeAccount('alpha#1', 'alpha'),
    makeAccount('beta#1', 'beta'),
  ];
  assert.equal(
    countFallbackPluginAccountsFromInstalled(accounts, [], false),
    2,
  );
});

test('countFallbackPluginAccountsFromInstalled reports zero without an enabled provider plugin', () => {
  const accounts = [
    makeAccount('alpha#1', 'alpha'),
    makeAccount('page#1', 'page-provider'),
  ];
  const installed = [
    makeInstalledPlugin('alpha', 'npm:alpha', { enabled: false }),
    makeInstalledPlugin('page', 'npm:page', {
      enabled: true,
      hasProviderEntry: false,
      providers: ['page-provider'],
    }),
  ];
  assert.equal(
    countFallbackPluginAccountsFromInstalled(accounts, installed, true),
    0,
  );
});

test('countFallbackPluginAccountsFromInstalled filters by declared providers when all enabled plugins declare them', () => {
  const accounts = [
    makeAccount('alpha#1', 'alpha'),
    makeAccount('alpha#2', 'alpha', { enabled: false }),
    makeAccount('beta#1', 'beta'),
    makeAccount('gamma#1', 'gamma'),
    makeAccount('custom-1#key', 'custom-1'),
  ];
  const installed = [
    makeInstalledPlugin('alpha', 'npm:alpha', { providers: [' alpha '] }),
    makeInstalledPlugin('beta', 'npm:beta', { providers: ['beta'] }),
    makeInstalledPlugin('gamma', 'npm:gamma', {
      enabled: false,
      providers: ['gamma'],
    }),
  ];
  // Disabled single-account entries still count, matching `accounts.length`.
  assert.equal(
    countFallbackPluginAccountsFromInstalled(accounts, installed, true),
    3,
  );
});

test('countFallbackPluginAccountsFromInstalled excludes known disabled provider ids for undeclared local plugins', () => {
  const accounts = [
    makeAccount('alpha#1', 'alpha'),
    makeAccount('gamma#1', 'gamma'),
    makeAccount('custom-1#key', 'custom-1'),
    makeAccount('other#1', 'other'),
  ];
  const installed = [
    makeInstalledPlugin('alpha', 'npm:alpha', { providers: ['alpha'] }),
    makeInstalledPlugin('local', 'local:undeclared', { providers: ['   '] }),
    makeInstalledPlugin('gamma', 'npm:gamma', {
      enabled: false,
      providers: ['gamma', 'alpha'],
    }),
  ];
  // `gamma` is disabled-only and dropped; `alpha` stays because an enabled
  // plugin declares it; undeclared/custom providers are kept conservatively.
  assert.equal(
    countFallbackPluginAccountsFromInstalled(accounts, installed, true),
    3,
  );
});

test('createCoalescedAsyncRunner runs a single call directly', async () => {
  const calls: number[] = [];
  const run = createCoalescedAsyncRunner<number, string>(
    async (options) => {
      calls.push(options);
      return `result-${options}`;
    },
    (pending, incoming) => pending + incoming,
  );
  assert.equal(await run(7), 'result-7');
  assert.deepEqual(calls, [7]);
});

test('createCoalescedAsyncRunner queues one trailing run when a call arrives in flight', async () => {
  const gates: Array<ReturnType<typeof deferred<string>>> = [];
  const calls: string[] = [];
  const run = createCoalescedAsyncRunner<string, string>(
    (options) => {
      calls.push(options);
      const gate = deferred<string>();
      gates.push(gate);
      return gate.promise;
    },
    (pending, incoming) => `${pending}+${incoming}`,
  );
  const first = run('A');
  const second = run('B');
  assert.deepEqual(calls, ['A']);
  gates[0].resolve('res-A');
  assert.equal(await first, 'res-A');
  assert.deepEqual(calls, ['A', 'B']);
  gates[1].resolve('res-B');
  assert.equal(await second, 'res-B');
  assert.deepEqual(calls, ['A', 'B']);
});

test('createCoalescedAsyncRunner merges all concurrent calls into one trailing execution', async () => {
  const gates: Array<ReturnType<typeof deferred<string>>> = [];
  const calls: string[] = [];
  const run = createCoalescedAsyncRunner<string, string>(
    (options) => {
      calls.push(options);
      const gate = deferred<string>();
      gates.push(gate);
      return gate.promise;
    },
    (pending, incoming) => `${pending}|${incoming}`,
  );
  const first = run('A');
  const second = run('B');
  const third = run('C');
  const fourth = run('D');
  assert.deepEqual(calls, ['A']);
  gates[0].resolve('first');
  assert.equal(await first, 'first');
  assert.deepEqual(calls, ['A', 'B|C|D']);
  gates[1].resolve('trailing');
  assert.deepEqual(await Promise.all([second, third, fourth]), [
    'trailing',
    'trailing',
    'trailing',
  ]);
  assert.deepEqual(calls, ['A', 'B|C|D']);
});

test('createCoalescedAsyncRunner recovers after a rejected execution and keeps pending work', async () => {
  const gates: Array<ReturnType<typeof deferred<string>>> = [];
  const calls: string[] = [];
  const run = createCoalescedAsyncRunner<string, string>(
    (options) => {
      calls.push(options);
      const gate = deferred<string>();
      gates.push(gate);
      return gate.promise;
    },
    (pending, incoming) => `${pending}+${incoming}`,
  );
  const first = run('first');
  const second = run('second');
  gates[0].reject(new Error('boom'));
  await assert.rejects(first, /boom/);
  assert.deepEqual(calls, ['first', 'second']);
  gates[1].resolve('recovered-second');
  assert.equal(await second, 'recovered-second');
  const third = run('third');
  assert.deepEqual(calls, ['first', 'second', 'third']);
  gates[2].resolve('ok-third');
  assert.equal(await third, 'ok-third');
});

test('createCoalescedAsyncRunner recovers after a synchronous throw', async () => {
  let attempts = 0;
  const run = createCoalescedAsyncRunner<number, number>(
    (options) => {
      attempts += 1;
      if (attempts === 1) {
        throw new Error('sync-boom');
      }
      return Promise.resolve(options + attempts);
    },
    (pending, incoming) => pending + incoming,
  );
  await assert.rejects(run(1), /sync-boom/);
  assert.equal(await run(2), 4);
});
