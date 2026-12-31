/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  buildPluginQuotaRows,
  getPluginKindCategory,
  getPluginPageTitle,
  getPluginTabTitle,
  hasExtensionCapabilities,
  hasPluginFsAccess,
  hasPluginPageCspDeclaration,
  hasPluginPagePolicy,
  hasPluginPageSurfaces,
  isAgentPluginKind,
  isChinaMirrorRegistry,
  isExtensionPluginKind,
  isMeaningfulExpiryDate,
  isProviderPluginKind,
  pluginModelKindForTest,
  pluginModelSupportsChat,
  pluginModelSupportsTest,
  redactPluginLog,
  resolveProviderKeysUrl,
  resolveProviderWebsiteUrl,
} from '../../../../../features/coding/plugins/utils/pluginFormatters.ts';
import type {
  PluginUsage,
  PluginUsageWindow,
} from '../../../../../services/pluginsApi.ts';

test('isChinaMirrorRegistry matches npmmirror and ignores trailing slashes', () => {
  assert.equal(isChinaMirrorRegistry('https://registry.npmmirror.com'), true);
  assert.equal(isChinaMirrorRegistry('https://registry.npmmirror.com/'), true);
  assert.equal(isChinaMirrorRegistry(' https://registry.npmmirror.com// '), true);
  assert.equal(isChinaMirrorRegistry('https://mirror.example/npmmirror.com/proxy'), true);
  assert.equal(isChinaMirrorRegistry('https://registry.npmjs.org'), false);
  assert.equal(isChinaMirrorRegistry('https://npm.company.internal'), false);
  assert.equal(isChinaMirrorRegistry(''), false);
  assert.equal(isChinaMirrorRegistry(null), false);
});

test('hasPluginFsAccess detects declared roots and fs/sqlite permissions', () => {
  assert.equal(hasPluginFsAccess({}), false);
  assert.equal(hasPluginFsAccess({ permissions: ['net:fetch'] }), false);
  assert.equal(hasPluginFsAccess({ permissions: ['fs:read'] }), true);
  assert.equal(hasPluginFsAccess({ permissions: ['fs:write'] }), true);
  assert.equal(hasPluginFsAccess({ permissions: ['sqlite:read'] }), true);
  assert.equal(
    hasPluginFsAccess({
      fsRoots: [{ id: 'root', path: '/tmp', kind: 'dir', mode: 'read', label: 'Tmp', reason: 'test' }],
    }),
    true,
  );
});

test('hasPluginPageSurfaces and hasPluginPagePolicy cover every embedded surface and csp declaration', () => {
  assert.equal(hasPluginPageSurfaces({}), false);
  assert.equal(
    hasPluginPageSurfaces({
      pages: [{ id: 'p', title: 'P', titles: {}, entryFile: 'index.html', keepAlive: true }],
    }),
    true,
  );
  assert.equal(
    hasPluginPageSurfaces({
      tabs: [{ id: 't', title: 'T', titles: {}, entryFile: 'index.html', keepAlive: true }],
    }),
    true,
  );
  assert.equal(
    hasPluginPageSurfaces({
      panels: [{ id: 'pn', slot: 'provider', title: 'PN', entryFile: 'panel.html' }],
    }),
    true,
  );
  assert.equal(
    hasPluginPageSurfaces({
      gatewayWidgets: [{
        id: 'g',
        title: 'G',
        titles: {},
        entryFile: 'widget.html',
        replaces: [],
        defaultSpan: 'full',
        defaultHeight: 220,
      }],
    }),
    true,
  );

  const emptyCsp = { scriptSrc: [], connectSrc: [], imgSrc: [], frameSrc: [] };
  const declaredCsp = { ...emptyCsp, connectSrc: ['https://api.example.com'] };
  assert.equal(hasPluginPageCspDeclaration(undefined), false);
  assert.equal(hasPluginPageCspDeclaration(emptyCsp), false);
  assert.equal(hasPluginPageCspDeclaration(declaredCsp), true);
  assert.equal(hasPluginPagePolicy({}), false);
  assert.equal(hasPluginPagePolicy({ pageCsp: emptyCsp }), false);
  assert.equal(hasPluginPagePolicy({ pageCsp: declaredCsp }), true);
  assert.equal(
    hasPluginPagePolicy({
      tabs: [{ id: 't', title: 'T', titles: {}, entryFile: 'index.html', keepAlive: true }],
    }),
    true,
  );
});

test('redactPluginLog masks headers, assignments and known key shapes', () => {
  assert.equal(
    redactPluginLog('Authorization: Bearer sk-abcdef1234567890'),
    'Authorization: ***',
  );
  assert.equal(
    redactPluginLog('GET https://api.test/v1?api_key=abcdef123456&model=x'),
    'GET https://api.test/v1?api_key=***&model=x',
  );
  assert.equal(
    redactPluginLog('{"apiKey": "sk-test1234567890", "ok": true}'),
    '{"apiKey": "***", "ok": true}',
  );
  assert.equal(
    redactPluginLog('client_secret=supersecretvalue'),
    'client_secret=***',
  );
  assert.equal(
    redactPluginLog('Cookie: session=abcdef123456; theme=dark'),
    'Cookie: ***',
  );
});

test('redactPluginLog leaves ordinary diagnostics readable', () => {
  assert.equal(
    redactPluginLog('request failed code=404 encode=abcdefgh'),
    'request failed code=404 encode=abcdefgh',
  );
  assert.equal(
    redactPluginLog('token refresh scheduled in 5 minutes'),
    'token refresh scheduled in 5 minutes',
  );
});

const windowOf = (patch: Partial<PluginUsageWindow>): PluginUsageWindow => ({
  name: '',
  used: null,
  resetsAt: '',
  resetSecs: 0,
  display: '',
  amount: 0,
  limit: 0,
  unit: '',
  span: 0,
  model: '',
  models: [],
  notModels: [],
  family: '',
  pool: '',
  aside: false,
  runsOutAt: '',
  runsOut: 0,
  credits: false,
  balance: null,
  ...patch,
});

test('buildPluginQuotaRows normalizes percent, amount and balance windows', () => {
  const rows = buildPluginQuotaRows(
    {
      windows: [
        windowOf({ name: '5h', used: 42 }),
        windowOf({ name: 'weekly', amount: 30, limit: 100, unit: 'credits' }),
        windowOf({ name: 'wallet', balance: 12.5, unit: 'USD', display: 'Credits left' }),
      ],
    } as unknown as PluginUsage,
    'en-US',
  );

  assert.equal(rows[0].percentText, '42%');
  assert.equal(rows[0].level, 'normal');
  assert.equal(rows[1].amountText, '30 / 100 credits');
  assert.equal(rows[1].percent, 30);
  assert.equal(rows[2].balanceText, '12.5 USD');
  assert.equal(rows[2].displayText, 'Credits left');
});

test('buildPluginQuotaRows prefers the structured amount over duplicate display text', () => {
  const rows = buildPluginQuotaRows(
    {
      windows: [
        windowOf({
          name: 'Add-on credits',
          amount: 0,
          limit: 1200,
          unit: 'credits',
          display: '0 / 1200 credits',
        }),
        windowOf({
          name: 'prepaid',
          amount: 130,
          unit: 'credits',
          display: '130 credits',
        }),
      ],
    } as unknown as PluginUsage,
    'en-US',
  );

  assert.equal(rows[0].amountText, '0 / 1,200 credits');
  assert.equal(rows[0].displayText, '');
  assert.equal(rows[1].amountText, '130 credits');
  assert.equal(rows[1].displayText, '');
});

test('buildPluginQuotaRows marks low remaining allowance as warning or error', () => {
  const rows = buildPluginQuotaRows(
    {
      windows: [
        windowOf({ name: 'tight', used: 75 }),
        windowOf({ name: 'spent', used: 96 }),
      ],
    } as unknown as PluginUsage,
    'en-US',
  );

  assert.equal(rows[0].level, 'warning');
  assert.equal(rows[1].level, 'error');
});

test('isMeaningfulExpiryDate drops sentinel, empty and unreadable expiries', () => {
  assert.equal(isMeaningfulExpiryDate('2026-11-29T02:05:00Z'), true);
  assert.equal(isMeaningfulExpiryDate('2026-11-29'), true);
  assert.equal(isMeaningfulExpiryDate('9999-12-31T00:00:00Z'), false, 'Qoder base plan sentinel');
  assert.equal(isMeaningfulExpiryDate('2999-01-01T00:00:00Z'), false, 'far-future sentinel');
  assert.equal(isMeaningfulExpiryDate('2998-12-31T23:59:59Z'), true, 'below the sentinel year');
  assert.equal(isMeaningfulExpiryDate('not a date'), false);
  assert.equal(isMeaningfulExpiryDate(''), false);
  assert.equal(isMeaningfulExpiryDate(null), false);
  assert.equal(isMeaningfulExpiryDate(undefined), false);
});

test('pluginModelSupportsChat keeps undeclared outputs chat-capable', () => {
  assert.equal(pluginModelSupportsChat({ outputs: [], outputsSaid: false }), true);
  assert.equal(pluginModelSupportsChat({ outputs: ['text'], outputsSaid: true }), true);
  assert.equal(pluginModelSupportsChat({ outputs: ['image'], outputsSaid: true }), false);
  assert.equal(pluginModelSupportsChat({ outputs: ['TEXT', 'image'], outputsSaid: true }), true);
  assert.equal(
    pluginModelSupportsChat({ outputs: ['text'], outputsSaid: true, serves: 'embedding' }),
    false,
  );
  assert.equal(
    pluginModelSupportsChat({ outputs: [], outputsSaid: false, serves: 'rerank' }),
    false,
  );
  assert.equal(
    pluginModelSupportsChat({ outputs: ['text'], outputsSaid: true, serves: '' }),
    true,
  );
});

const modelForTest = (
  patch: Partial<{
    id: string;
    name: string;
    apiId: string;
    outputs: string[];
    outputsSaid: boolean;
    serves: 'embedding' | 'rerank' | '';
  }> = {},
) => ({
  id: 'gpt-4o',
  name: 'GPT-4o',
  apiId: 'gpt-4o',
  outputs: ['text'],
  outputsSaid: true,
  serves: '' as '' | 'embedding' | 'rerank',
  ...patch,
});

test('pluginModelKindForTest resolves serves first, then chat, then id inference', () => {
  assert.equal(pluginModelKindForTest(modelForTest()), 'chat');
  assert.equal(
    pluginModelKindForTest(modelForTest({ outputs: [], outputsSaid: false })),
    'chat',
  );
  assert.equal(pluginModelKindForTest(modelForTest({ serves: 'embedding' })), 'embedding');
  assert.equal(
    pluginModelKindForTest(modelForTest({ serves: 'rerank', outputs: ['image'], outputsSaid: true })),
    'rerank',
  );
  assert.equal(
    pluginModelKindForTest(modelForTest({
      id: 'text-embedding-3-small',
      name: 'Text Embedding 3 Small',
      outputs: ['image'],
      outputsSaid: true,
    })),
    'embedding',
  );
  assert.equal(
    pluginModelKindForTest(modelForTest({
      id: 'jina-reranker-v2',
      name: 'Reranker',
      apiId: 'jina-reranker-v2',
      outputs: ['image'],
      outputsSaid: true,
    })),
    'rerank',
  );
  assert.equal(
    pluginModelKindForTest(modelForTest({
      id: 'gpt-image-1',
      name: 'GPT Image',
      apiId: 'gpt-image-1',
      outputs: ['image'],
      outputsSaid: true,
    })),
    null,
  );
});

test('pluginModelSupportsTest accepts chat, embedding and rerank but not media models', () => {
  assert.equal(pluginModelSupportsTest(modelForTest()), true);
  assert.equal(pluginModelSupportsTest(modelForTest({ serves: 'embedding' })), true);
  assert.equal(pluginModelSupportsTest(modelForTest({ serves: 'rerank' })), true);
  assert.equal(
    pluginModelSupportsTest(modelForTest({ id: 'gpt-image-1', outputs: ['image'], outputsSaid: true })),
    false,
  );
});

test('resolveProviderWebsiteUrl accepts only https URLs with a host and no userinfo', () => {
  const website = resolveProviderWebsiteUrl('https://vendor.example.com/home?ref=app');
  assert.deepEqual(website, {
    href: 'https://vendor.example.com/home?ref=app',
    hostname: 'vendor.example.com',
  });
  assert.equal(resolveProviderWebsiteUrl('http://vendor.example.com'), null);
  assert.equal(resolveProviderWebsiteUrl('https://vendor.example.com@elsewhere.net'), null);
  assert.equal(resolveProviderWebsiteUrl('https://user:pass@vendor.example.com'), null);
  assert.equal(resolveProviderWebsiteUrl('javascript:alert(1)'), null);
  assert.equal(resolveProviderWebsiteUrl(''), null);
  assert.equal(resolveProviderWebsiteUrl(null), null);
  assert.equal(resolveProviderWebsiteUrl(undefined), null);
});

test('resolveProviderKeysUrl accepts http(s) URLs without userinfo and reports punycode hosts', () => {
  assert.deepEqual(resolveProviderKeysUrl('http://localhost:8080/keys'), {
    href: 'http://localhost:8080/keys',
    hostname: 'localhost',
  });
  const idn = resolveProviderKeysUrl('https://例子.测试/keys?q=1');
  assert.deepEqual(idn, {
    href: 'https://xn--fsqu00a.xn--0zwm56d/keys?q=1',
    hostname: 'xn--fsqu00a.xn--0zwm56d',
  });
  assert.equal(resolveProviderKeysUrl('https://vendor.com@elsewhere.net'), null);
  assert.equal(resolveProviderKeysUrl('https://user:pass@vendor.com'), null);
  assert.equal(resolveProviderKeysUrl('ftp://vendor.com/keys'), null);
  assert.equal(resolveProviderKeysUrl('javascript:alert(1)'), null);
  assert.equal(resolveProviderKeysUrl('not a url'), null);
  assert.equal(resolveProviderKeysUrl(`https://vendor.com/${'a'.repeat(2048)}`), null);
});

test('getPluginKindCategory treats an empty market kind as provider', () => {
  assert.equal(getPluginKindCategory(''), 'provider');
  assert.equal(getPluginKindCategory('middleware'), 'middleware');
  assert.equal(getPluginKindCategory('both'), 'both');
  assert.equal(getPluginKindCategory('page'), 'page');
});

test('getPluginKindCategory maps hooks to middleware like the backend', () => {
  assert.equal(getPluginKindCategory('hooks'), 'middleware');
  assert.equal(getPluginKindCategory(' HOOKS '), 'middleware');
  assert.equal(getPluginKindCategory('middleware'), 'middleware');
});

test('getPluginKindCategory recognizes exactly the extension category', () => {
  assert.equal(getPluginKindCategory('extension'), 'extension');
  assert.equal(getPluginKindCategory(' Extension '), 'extension');
  assert.equal(getPluginKindCategory('privacy'), 'extension');
  assert.equal(getPluginKindCategory(' Privacy '), 'extension');
  assert.equal(getPluginKindCategory('unknown'), 'unknown');
});

test('extension kind helpers stay exclusive with legacy kinds', () => {
  assert.equal(isExtensionPluginKind('extension'), true);
  assert.equal(isExtensionPluginKind('provider'), false);
  assert.equal(isAgentPluginKind('extension'), false);
  assert.equal(isProviderPluginKind('extension'), false);
});

test('hasExtensionCapabilities covers kind, tabs and readers', () => {
  assert.equal(hasExtensionCapabilities({ kind: 'extension' }), true);
  assert.equal(hasExtensionCapabilities({
    kind: 'provider',
    tabs: [{ id: 'board' } as never],
  }), true);
  assert.equal(hasExtensionCapabilities({
    kind: 'page',
    readers: [{ id: 'reader' } as never],
  }), true);
  assert.equal(hasExtensionCapabilities({
    kind: 'provider',
    tabs: [],
    readers: [],
  }), false);
});

test('hasExtensionCapabilities treats a declared tray menu as an extension', () => {
  assert.equal(hasExtensionCapabilities({
    kind: 'provider',
    contributions: { hasTray: true },
  }), true);
  assert.equal(hasExtensionCapabilities({
    kind: 'provider',
    tray: {
      title: 'Demo',
      titles: {},
      items: [{
        kind: 'item',
        id: 'run',
        title: 'Run',
        titles: {},
        enabled: true,
        checked: false,
        action: 'event',
        tabId: null,
        openTab: false,
        url: null,
        profile: null,
        width: null,
        height: null,
        children: [],
      }],
    },
  }), true);
  assert.equal(hasExtensionCapabilities({
    kind: 'provider',
    contributions: { hasTray: false },
    tray: { title: '', titles: {}, items: [] },
  }), false);
});

test('getPluginPageTitle uses the language, its family, then the plain title', () => {
  const titles = { 'zh-CN': '控制台', zh: '控制台简', en: 'Console' };
  assert.equal(getPluginPageTitle({ title: 'Fallback', titles }, 'zh-CN'), '控制台');
  assert.equal(getPluginPageTitle({ title: 'Fallback', titles }, 'zh-TW'), '控制台简');
  assert.equal(getPluginPageTitle({ title: 'Fallback', titles: {} }, 'fr-FR'), 'Fallback');
});

test('getPluginTabTitle reuses the page title fallback', () => {
  const tab = { title: 'Fallback', titles: { 'zh-CN': '看板', en: 'Board' } };
  assert.equal(getPluginTabTitle(tab, 'zh-CN'), '看板');
  assert.equal(getPluginTabTitle(tab, 'en-US'), 'Board');
  assert.equal(getPluginTabTitle({ title: 'Plain' }, 'en-US'), 'Plain');
  assert.equal(
    getPluginTabTitle({ title: 'Plain', titles: { zh: '中文' } }, 'zh-TW'),
    '中文',
  );
});
