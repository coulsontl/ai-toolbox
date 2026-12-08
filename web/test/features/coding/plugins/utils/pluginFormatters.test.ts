/// <reference types="node" />

import test from 'node:test';
import assert from 'node:assert/strict';

import {
  buildPluginQuotaRows,
  getPluginKindCategory,
  getPluginPageTitle,
  isAgentPluginKind,
  isChinaMirrorRegistry,
  isMeaningfulExpiryDate,
  isProviderPluginKind,
  isReaderPluginKind,
  pluginModelSupportsChat,
  redactPluginLog,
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
});

test('getPluginKindCategory treats an empty market kind as provider', () => {
  assert.equal(getPluginKindCategory(''), 'provider');
  assert.equal(getPluginKindCategory('middleware'), 'middleware');
  assert.equal(getPluginKindCategory('both'), 'both');
  assert.equal(getPluginKindCategory('page'), 'page');
});

test('getPluginKindCategory recognizes reader plugins', () => {
  assert.equal(getPluginKindCategory('reader'), 'reader');
  assert.equal(getPluginKindCategory(' Reader '), 'reader');
  assert.equal(getPluginKindCategory('unknown'), 'unknown');
});

test('reader kind helpers stay mutually exclusive with legacy kinds', () => {
  assert.equal(isReaderPluginKind('reader'), true);
  assert.equal(isReaderPluginKind('provider'), false);
  assert.equal(isAgentPluginKind('reader'), false);
  assert.equal(isProviderPluginKind('reader'), false);
});

test('getPluginPageTitle uses the language, its family, then the plain title', () => {
  const titles = { 'zh-CN': '控制台', zh: '控制台简', en: 'Console' };
  assert.equal(getPluginPageTitle({ title: 'Fallback', titles }, 'zh-CN'), '控制台');
  assert.equal(getPluginPageTitle({ title: 'Fallback', titles }, 'zh-TW'), '控制台简');
  assert.equal(getPluginPageTitle({ title: 'Fallback', titles: {} }, 'fr-FR'), 'Fallback');
});
